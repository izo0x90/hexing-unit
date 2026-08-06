# Pluggable Column-Based Viewer: Complete Architecture Plan & Technical Specification

This document defines the complete technical specification, non-negotiable invariants, structural signatures, single-line responsibilities, and refactoring targets for the pluggable, zero-allocation visual transformer system of our high-performance file viewer.

It merges all requirements of our dynamic layout engine, zero-allocation scrolling, and symmetrical BAML-TOON agent representation into a single canonical source of truth.

---

## 1. Non-Negotiable System Invariants

1.  **Dynamic Layout Sovereignty:** The TUI layout engine is the absolute dictator of columns (`cols`) and row heights (`rows`) on-the-fly. The visual transformer must adapt dynamically to whatever parameters are passed to it at runtime. No column widths or window bounds are ever hardcoded or constant.
2.  **Absolute Zero-Allocation Guarantee:** Active scrolling, viewport sliding, or agent stream requests must execute with **exactly zero heap allocations** after the initial layout sizing or terminal resizing.
3.  **Zero Magic Numbers:** All layouts, sizing, formatting, and buffer pre-allocations must be computed dynamically and declaratively from central config and layout constants (e.g., `layout_consts::ADDRESS_WIDTH_CHAR` and `layout_consts::HEX_BYTE_STR_STRIDE`). No hardcoded offsets or multipliers can be used.
4.  **No Lifetime Contagion:** The `ViewTransformer` trait must remain completely lifetime-free (`'static`) to prevent dynamic lifetimes from propagating virally into layout layers (`AppLayer`), controller state (`UIApp`), and widget views (`MainView`).
5.  **Pure Model-View Separation:** The viewport coordinator (`BufferedFileView`) knows only how to slide and slice raw bytes. It has zero knowledge of ASCII, hex characters, line numbers, or visual formatting.

---

## 2. Core Data Structures & Type Signatures

These structures define the metadata, sizing, and roles of the dynamic columns (panes) represented on the screen.

### `PaneKind` (Enum)
```rust
pub enum PaneKind {
    /// Decorative, indexing, or navigation labels (e.g., Address, Line Number, File Offset)
    Header,
    /// Main printable content (e.g., Hex Bytes, printable ASCII characters, parsed fields)
    Content,
}
```
*Specifies whether a visual layout column represents a navigation offset/address or actual file byte content.*

### `PaneWidth` (Enum)
```rust
pub enum PaneWidth {
    /// A fixed number of terminal characters (e.g., layout_consts::ADDRESS_WIDTH_CHAR)
    Fixed(usize),
    /// A proportional ratio of the remaining horizontal screen space (e.g., Hex takes 2x space of Symbol)
    Proportional(u16),
}
```
*Determines whether a pane occupies a static character width or a proportional share of remaining screen space.*

### `PaneMetadata` (Struct)
```rust
pub struct PaneMetadata {
    /// Unique programmatic identifier (e.g., "address", "hex", "symbol", "line_num", "content")
    pub id: &'static str,
    /// Human-readable title displayed on the panel border
    pub title: &'static str,
    /// Horizontal sizing behavior
    pub suggested_width: PaneWidth,
    /// The semantic role of the pane
    pub kind: PaneKind,
    /// Declarative, zero-cost mathematical formula to calculate the worst-case 
    /// formatted character size for this pane per line.
    pub worst_case_chars_per_row: fn(cols: usize) -> usize,
}
```
*Defines the layout, title, identifier, and semantic role of a specific visual column, providing zero-cost, declarative row size capacity calculations.*

---

## 3. The Abstract `ViewTransformer` Trait

Any visualizer plugin (including our built-in Hex + Symbol and Plain Text modes) implements this trait. It acts as the stateful presenter, holding its pre-allocated formatting buffers.

```rust
pub trait ViewTransformer {
    /// Unique identifier of the visualizer plugin.
    fn id(&self) -> &'static str;

    /// The list of active panes (columns) this transformer outputs.
    fn panes(&self) -> &[PaneMetadata];

    /// Transforms a raw, read-only byte slice of viewport data in a single pass.
    /// This method performs dynamic pre-allocation and contains zero heap allocations during scrolling.
    /// 
    /// # Arguments
    /// * `bytes` - The raw, read-only byte slice of the active viewport.
    /// * `cols` - The current layout width (bytes per row).
    /// * `start_offset` - The absolute file byte offset representing the start of the viewport.
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64);

    /// The total number of printable lines populated in the last transform pass.
    fn line_count(&self) -> usize;

    /// Returns a specific formatted line, safely bound to the lifetime of `&self` (For TUI).
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;

    /// Returns the pre-formatted BAML-TOON style representation of the active view, 
    /// safely bound to the lifetime of `&self` (For MCP Agent).
    fn get_agent_representation<'a>(&'a self) -> &'a str;
}
```
*An abstract interface for pluggable visualizers that format raw viewport bytes into column-based string slices in a single pass, ensuring reciprocal data outputs for human operators and AI agents.*

---

## 4. Concrete Multi-Pane Implementations

We implement two core transformers to replace our current hardcoded layouts. They contain persistent formatting string buffers and boundary index tables, avoiding any self-referential compiler errors:

### A. The Hex & Symbol Visualizer
```rust
pub struct HexSymbolTransformer {
    pub panes: Vec<PaneMetadata>,
    pub visible_rows: usize,
    
    // Persistent flat buffers (re-used across transform calls)
    pub address_buffer: String,
    pub hex_buffer: String,
    pub str_esc_buffer: String,
    pub agent_buffer: String,
    
    // Character boundaries inside our persistent flat buffers (completely lifetime-free integer offsets)
    pub address_boundaries: Vec<(usize, usize)>,
    pub hex_boundaries: Vec<(usize, usize)>,
    pub str_boundaries: Vec<(usize, usize)>,
}

impl ViewTransformer for HexSymbolTransformer {
    fn id(&self) -> &'static str { "core.hex_symbol" }
    fn panes(&self) -> &[PaneMetadata] { &self.panes }
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64);
    fn line_count(&self) -> usize { self.visible_rows }
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;
    fn get_agent_representation<'a>(&'a self) -> &'a str { &self.agent_buffer }
}
```
*A concrete implementation of `ViewTransformer` that formats bytes into parallel Address, Hex, and Symbol text columns in a single pass.*

### B. The Plain Text Visualizer
```rust
pub struct PlainTextTransformer {
    pub panes: Vec<PaneMetadata>,
    pub visible_rows: usize,
    
    // Persistent flat buffers
    pub line_buffer: String,
    pub text_buffer: String,
    pub agent_buffer: String,
    
    // Character boundaries
    pub line_boundaries: Vec<(usize, usize)>,
    pub text_boundaries: Vec<(usize, usize)>,
}

impl ViewTransformer for PlainTextTransformer {
    fn id(&self) -> &'static str { "core.plain_text" }
    fn panes(&self) -> &[PaneMetadata] { &self.panes }
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64);
    fn line_count(&self) -> usize { self.visible_rows }
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;
    fn get_agent_representation<'a>(&'a self) -> &'a str { &self.agent_buffer }
}
```
*A concrete implementation of `ViewTransformer` that formats raw plaintext lines with aligned, dynamically computed line number boundaries.*

---

## 5. Dynamic Pre-Allocation Capacity Mechanics

To guarantee zero heap allocations during scrolling while maintaining absolute compatibility with terminal resizes:

1.  At the start of `transform(bytes, cols, start_offset)`, the transformer dynamically computes the required heap capacity based on actual runtime parameters and configuration constants on-the-fly:
    ```rust
    // Address Pane Capacity
    let required_address_cap = lines * layout_consts::ADDRESS_WIDTH_CHAR as usize;
    
    // Hex Pane Capacity
    let required_hex_cap = bytes.len() * layout_consts::HEX_BYTE_STR_STRIDE;
    
    // Symbol Pane Capacity (worst-case multi-byte UTF-8 or control picture expansion)
    let required_str_cap = bytes.len() * (layout_consts::BYTES_PER_CHAR_FACTOR as usize * 2);
    
    // Agent TOON Buffer Capacity
    let delimiters_per_line = self.panes.len(); // (N - 1) tabs + 1 newline = N characters per line
    let mut worst_case_chars_per_line = 0;
    for pane in &self.panes {
        worst_case_chars_per_line += (pane.worst_case_chars_per_row)(cols);
    }
    let required_agent_cap = lines * (worst_case_chars_per_line + delimiters_per_line) + 32;
    ```
2.  The transformer compares these against its current buffer capacities, growing them using `.reserve()` **only if** the active boundaries are exceeded (e.g., during window resize).
3.  The buffers are then reset using `.clear()`—which resets their length to `0` but preserves the heap memory intact.
4.  All subsequent formatting and boundary indexing run completely inside pre-allocated, safe memory with **exactly zero allocations**.

---

## 6. Symmetrical Agent TOON Serialization

To achieve maximum token efficiency (reducing payload costs by up to 4x) and maximum AI comprehension, the transformer serializes its internal state into a compact, tab-delimited, header-aligned **TOON (Token-Oriented Object Notation)** format.

The header is declared once at the top, and subsequent rows are delimited without key repetition or redundant quote overhead, aligning perfectly with LLM self-attention models:

```text
address          hex                                      symbol
00000000-00000f  504b030414000800080000000000000000000000 PK················
00000010-00001f  2da35852f1b3fca63001b8040000000000000000 -·XR··············
```

---

## 7. Refactoring Targets: Porting & Slimming Down Legacy Structures

To complete the decoupling of concerns, we will modify our existing models as follows:

### A. Slimming Down `BufferedFileView` (in `src/buffered_file.rs`)
We will strip all rendering buffers, scratchpads, and formatting states out of `BufferedFileView`, leaving it as a pure coordinate and I/O viewport.

#### Old Struct Signature:
```rust
pub struct BufferedFileView {
    pub buff_file: BufferedFile,
    pub start: usize,
    pub size: usize,
    pub hex_buffer: String,
    pub str_buffer: String,
    pub str_esc_buffer: String,
    str_scratchpad: Vec<u8>,
    str_escaped_byteoffsets: Vec<usize>,
    pub str_continuation_mask: Vec<bool>,
}
```

#### New Struct Signature:
```rust
pub struct BufferedFileView {
    pub buff_file: BufferedFile,
    pub start: usize,
    pub size: usize,
}
```
*Slimmed to hold only the raw file buffer, viewport start, and viewport length, removing all rendering responsibilities.*

### B. Specific Method Depletions from `BufferedFileView`
We will delete the following monolithic, tightly-coupled methods from `BufferedFileView` and port their core algorithms into `HexSymbolTransformer`'s single-pass pipeline:
1.  **`BufferedFileView::render_hex`** (Method - *Removed*)
    ```rust
    pub fn render_hex(&mut self);
    ```
    *Removed from the viewport coordinator to decouple raw file bytes from hexadecimal formatting.*
2.  **`BufferedFileView::render_string`** (Method - *Removed*)
    ```rust
    pub fn render_string(&mut self);
    ```
    *Removed from the viewport coordinator to decouple raw file bytes from control picture mapping and UTF-8 escaping.*
3.  **`BufferedFileView::split_to_lines`** (Method - *Removed*)
    ```rust
    pub fn split_to_lines(&mut self, line_len_bytes: usize) -> (Vec<&str>, Vec<&str>);
    ```
    *Removed to prevent double-pass string scanning and decouple viewport limits from row layout sizes.*
