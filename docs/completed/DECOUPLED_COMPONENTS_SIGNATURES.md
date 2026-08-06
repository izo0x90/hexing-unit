# Decoupled Core Components: Signatures & Responsibilities

This document defines the exact structural signatures and single-line responsibilities of the new pluggable column-based components we are creating, and the existing viewport structures we are slimming down.

---

## 1. New Components to Create

### `PaneKind` (Enum)
```rust
pub enum PaneKind {
    Header,
    Content,
}
```
*Specifies whether a visual layout column represents a navigation offset/address or actual file byte content.*

### `PaneWidth` (Enum)
```rust
pub enum PaneWidth {
    Fixed(usize),
    Proportional(u16),
}
```
*Determines whether a pane occupies a static character width or a proportional share of remaining screen space.*

### `PaneMetadata` (Struct)
```rust
pub struct PaneMetadata {
    pub id: &'static str,
    pub title: &'static str,
    pub suggested_width: PaneWidth,
    pub kind: PaneKind,
}
```
*Defines the layout, title, identifier, and semantic role of a specific visual column.*

### `ViewTransformer` (Trait)
```rust
pub trait ViewTransformer {
    /// Unique identifier of the visualizer plugin.
    fn id(&self) -> &'static str;

    /// The list of active panes (columns) this transformer outputs.
    fn panes(&self) -> &[PaneMetadata];

    /// Transforms a raw, read-only byte slice of viewport data in a single pass.
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64);

    /// The total number of printable lines populated in the last transform pass.
    fn line_count(&self) -> usize;

    /// Returns a specific formatted line, safely bound to the lifetime of `&self`.
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;
}
```
*An abstract interface for pluggable visualizers that format raw viewport bytes into column-based string slices in a single pass.*

### `HexSymbolTransformer` (Struct)
```rust
pub struct HexSymbolTransformer {
    pub panes: Vec<PaneMetadata>,
    pub visible_rows: usize,
    
    // Persistent flat buffers (re-used across transform calls)
    pub address_buffer: String,
    pub hex_buffer: String,
    pub str_esc_buffer: String,
    
    // Character boundaries inside our persistent flat buffers
    pub address_boundaries: Vec<(usize, usize)>,
    pub hex_boundaries: Vec<(usize, usize)>,
    pub str_boundaries: Vec<(usize, usize)>,
}
```
*A concrete implementation of `ViewTransformer` that formats bytes into parallel Address, Hex, and Symbol text columns in a single pass.*

---

## 2. Components to Remove or Slim Down

### `BufferedFileView` (Struct - *Slimmed Down*)

#### Old Signature:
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

#### New Signature:
```rust
pub struct BufferedFileView {
    pub buff_file: BufferedFile,
    pub start: usize,
    pub size: usize,
}
```
*Slimmed to hold only the raw file buffer, viewport start, and viewport length, removing all rendering responsibilities.*

### `BufferedFileView::render_hex` (Method - *Removed*)
```rust
pub fn render_hex(&mut self);
```
*Removed from the viewport coordinator to decouple raw file bytes from hexadecimal formatting.*

### `BufferedFileView::render_string` (Method - *Removed*)
```rust
pub fn render_string(&mut self);
```
*Removed from the viewport coordinator to decouple raw file bytes from control picture mapping and UTF-8 escaping.*

### `BufferedFileView::split_to_lines` (Method - *Removed*)
```rust
pub fn split_to_lines(&mut self, line_len_bytes: usize) -> (Vec<&str>, Vec<&str>);
```
*Removed to prevent double-pass string scanning and decouple viewport limits from row layout sizes.*
