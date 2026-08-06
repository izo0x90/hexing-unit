# Layout Constants & Dynamic Sizing Evaluation

Summary evaluation of hard-coded layout constants versus dynamic on-the-fly calculations across the codebase.

## Layout Sizing Breakdown

| Category | Item | Sizing Strategy | Location |
| :--- | :--- | :--- | :--- |
| **Calculated** | Bytes per line ($B$) | Dynamic ($B += 2$ until max screen fit) | `ViewTransformer::calculate_cols` |
| **Calculated** | Viewport Rows | Dynamic ($(H - 2) - \text{borders}$) | `MainView::calculate_layouts` |
| **Calculated** | Symbol Pane Width | Constrained to exact $B$ via `Constraint::Min(0)` | `MainView::calculate_layouts` |
| **Calculated** | Buffer Allocations | Pre-allocated based on $rows \times cols \times \text{worst\_case}$ | `reserve_capacities` |
| **Calculated** | Plain Text Wrapping | Dynamic based on UTF-8 character length | `PlainTextTransformer::compute_segments` |
| **Calculated** | Status Bar Content | Responsive based on `footer_width` breakpoints | `build_footer_right_str` |
| **Hard-coded** | Address Width | Fixed 35 cols ($16 + 1 + 16 + 2$) | `config::layout_consts` |
| **Hard-coded** | Hex Byte Stride | Fixed 2 hex chars per byte | `config::layout_consts` |
| **Hard-coded** | Border Overheads | Fixed 2 cols (H), 2 lines (V) | `config::layout_consts` |
| **Hard-coded** | Breakpoints | Fixed 95 (Large), 65 (Medium), 8 (Min bytes) | `config::layout_consts` |
| **Gap / To Refactor** | Shell Render Loop | Refactor to consume pre-styled spans via `fill_pane_spans` | `src/ui.rs` (`render_pane`) |
| **Gap / To Refactor** | Layout Solver | Delegate directly to `transformer.calculate_cols` | `src/ui.rs` (`calculate_layouts`) |
| **Gap / To Refactor** | Preview Address Format | Change `{:08x}` to 16-char `{:016x}` formatting | `src/picker.rs` (`draw_preview_rows`) |

## Hard-Coded Constants Inventory (`src/config.rs`)

### Address & Section Sizing
- `ADDRESS_SECTION_WIDTH_CHAR = 16` (16 hex digits per range bound)
- `ADDRESS_SEPARATOR_WIDTH_CHAR = 1` (`"-"` range separator)
- `ADDRESS_SECTION_COUNT = 2` (start address & end address)
- `ADDRESS_WIDTH_CHAR = 35` ($16 \times 2 + 1 + 2 \text{ borders}$)

### Hex View Formatting
- `CHARS_PER_HEX_BYTE = 2` (2 hex digits per byte)
- `HEX_VIEW_SECTION_WIDTH_BYTES = 2` (2 bytes per hex section)
- `HEX_SECTION_SEPARATOR = "-"` (section divider)

### Border & Margin Overhead
- `BLOCK_VERTICAL_OVERHEAD = 2` (Top + Bottom border lines)
- `BLOCK_HORIZONTAL_OVERHEAD = 2` (Left + Right border columns)
- `HEADER_HEIGHT_LINES = 1` (Title bar height)
- `FOOTER_HEIGHT_LINES = 1` (Status bar height)

### Preview & Overlay Spacing
- `PREVIEW_ADDRESS_WIDTH = 16`
- `PREVIEW_HEX_OFFSET_X = 18`
- `PREVIEW_SEP1_WIDTH = 2`
- `PREVIEW_SEP2_WIDTH = 2`
- `PREVIEW_STRIDE_PER_BYTE = 4`
- `PICKER_RECT_WIDTH = 85`
- `PICKER_RECT_HEIGHT = 80`
- `PICKER_INPUT_HEIGHT = 3`
- `PICKER_PREVIEW_SPLIT = 45`

### Breakpoints & Limits
- `LARGE_LAYOUT_BREAKPOINT = 95`
- `MEDIUM_LAYOUT_BREAKPOINT = 65`
- `MIN_BYTES_PER_LINE = 8`
- `MAX_CANDIDATE_BYTES_PER_LINE = 1024`

## On-the-Fly Dynamic Calculations

1. **Byte Density ($B$)**: Computed via `ViewTransformer::calculate_cols` based on total width $W$.
2. **Slack Absorption**: Absorbs terminal slack into `Constraint::Min(0)` to keep inner symbol pane width = $B$.
3. **Viewport Row Height**: Dynamically derived as `(height - vertical_overhead)`.
4. **Buffer Pre-allocations**: Sized dynamically via `reserve_capacities` from `lines * cols * worst_case_chars_per_row`.
5. **UTF-8 Wrap Segmentation**: Dynamic byte slicing via `compute_segments` using UTF-8 char length lookahead.
6. **Responsive Footer Layout**: Dynamically selects status bar detail level based on current footer width.
