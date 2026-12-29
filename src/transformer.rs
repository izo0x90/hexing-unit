//! Dedicated module providing view transformers and layout structures for hex and plain text visualization.
//!
//! This module defines core view transformation interfaces, span descriptors, and built-in visualizers.
//! It is strictly isolated from low-level file I/O in `buffered_file.rs`.

use std::borrow::Cow;
use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;
use crate::app_config::HexWidthMode;
use crate::backing::BackingReadHandle;
use crate::buffered_file::{special_chars, ByteCategory};
use ratatui::style::Style;
use crate::config::{
    Theme, PANE_ID_ADDRESS, PANE_ID_CONTENT, PANE_ID_HEX, PANE_ID_LINE_NUM, PANE_ID_SYMBOL,
    TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};

pub use crate::config::{PaneKind, PaneMetadata, PaneWidth};

/// Classification of special characters for semantic tokenization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialCharKind {
    Continuation,
    Null,
    Control,
    Other,
    Printable,
}

/// Semantic token classification for headless rendering without theme coupling.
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
    DiffByte,
    ActiveDiffByte,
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
            SpanToken::Cursor => theme.style_other.add_modifier(ratatui::style::Modifier::REVERSED | ratatui::style::Modifier::BOLD),
            SpanToken::SearchMatch => theme.search,
            SpanToken::ActiveSearchMatch => theme.inc_search,
            SpanToken::DiffByte => theme.diff_byte,
            SpanToken::ActiveDiffByte => theme.active_diff_byte,
        }
    }
}

/// Pre-styled or semantic visual span descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpanDescriptor {
    pub token: SpanToken,
    pub start: usize,
    pub end: usize,
}

/// Viewport-projected byte range `[start, end)` for inline diff highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffHighlightRange {
    pub start: u64,
    pub end: u64,
    pub active: bool,
}

const DIFF_RANGES_INIT_CAP: usize = crate::config::layout_consts::TUI_DIFF_MAX_RUNS * 2 + 2;

/// Adaptive address column format chosen from available terminal width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressFormat {
    /// Full 64-bit start-end range (`0000000000000000-000000000000000f`, 33 inner chars).
    Range64,
    /// Single 64-bit row start address (`0000000000000000`, 16 inner chars) for 54..79 col terminals.
    Single64,
    /// Compact 32-bit+ row start address (`00000000`, 8 inner chars) for ultra-narrow terminals.
    Single32,
}

/// Single-source-of-truth address column layout shared by width math, pane constraints, and formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressLayout {
    pub format: AddressFormat,
    pub inner_width: usize,
    pub outer_width: usize,
}

impl AddressLayout {
    pub const FULL_RANGE_64: Self = Self {
        format: AddressFormat::Range64,
        inner_width: crate::config::layout_consts::ADDRESS_INNER_RANGE64,
        outer_width: crate::config::layout_consts::ADDRESS_INNER_RANGE64
            + crate::config::layout_consts::ADDRESS_BORDER_OVERHEAD,
    };

    pub const SINGLE_64: Self = Self {
        format: AddressFormat::Single64,
        inner_width: crate::config::layout_consts::ADDRESS_INNER_SINGLE64,
        outer_width: crate::config::layout_consts::ADDRESS_INNER_SINGLE64
            + crate::config::layout_consts::ADDRESS_BORDER_OVERHEAD,
    };

    pub const SINGLE_32: Self = Self {
        format: AddressFormat::Single32,
        inner_width: crate::config::layout_consts::ADDRESS_INNER_SINGLE32,
        outer_width: crate::config::layout_consts::ADDRESS_INNER_SINGLE32
            + crate::config::layout_consts::ADDRESS_BORDER_OVERHEAD,
    };

    /// Selects the widest address column layout that preserves readable hex + symbol panes.
    pub fn for_width(avail_width: usize) -> Self {
        use crate::config::layout_consts::{ADDRESS_MEDIUM_BREAKPOINT, ADDRESS_WIDE_BREAKPOINT};
        if avail_width >= ADDRESS_WIDE_BREAKPOINT {
            Self::FULL_RANGE_64
        } else if avail_width >= ADDRESS_MEDIUM_BREAKPOINT {
            Self::SINGLE_64
        } else {
            Self::SINGLE_32
        }
    }

    /// Formats one row address cell according to this layout.
    pub fn format_row(self, out: &mut String, abs_start: u64, row_len: usize) {
        match self.format {
            AddressFormat::Range64 => {
                let abs_end = abs_start.saturating_add(row_len as u64).saturating_sub(1);
                let _ = write!(
                    out,
                    "{:016x}{}{:016x}",
                    abs_start,
                    crate::config::layout_consts::HEX_SECTION_SEPARATOR,
                    abs_end
                );
            }
            AddressFormat::Single64 => {
                let _ = write!(out, "{:016x}", abs_start);
            }
            AddressFormat::Single32 => {
                let _ = write!(out, "{:08x}", abs_start as u32);
            }
        }
    }
}

/// Abstract interface for pluggable visualizers that format raw viewport bytes
/// into pre-styled column-based spans and lines in a single pass, producing reciprocal
/// outputs for human operators (TUI lines) and AI agents (BAML-TOON serialization).
/// Requires Send + Sync and 'static lifetime bounds.
pub trait ViewTransformer: Send + Sync {
    /// Creates a clean-slate transformer instance pre-allocating identical buffer capacities
    /// without copying populated buffer contents or leaking stale data across thread boundaries.
    fn clone_box(&self) -> Box<dyn ViewTransformer + 'static>;

    /// Returns the unique identifier of the visualizer plugin.
    fn id(&self) -> &str;

    /// Returns the ordered list of active panes (columns) this transformer outputs.
    fn panes(&self) -> &[PaneMetadata];

    /// Calculates the optimal column width for a given total character width.
    fn calculate_cols(&self, total_char_width: usize) -> usize {
        total_char_width
    }

    /// Calculates the inner content width for each pane given a column count.
    fn pane_widths(&self, cols: usize) -> Vec<usize> {
        self.panes()
            .iter()
            .map(|p| (p.worst_case_chars_per_row)(cols))
            .collect()
    }

    /// Calculates pane inner widths aware of the available terminal width (for adaptive headers).
    fn pane_widths_for_width(&self, cols: usize, _total_char_width: usize) -> Vec<usize> {
        self.pane_widths(cols)
    }

    /// Configures width-dependent internal formatting (such as adaptive address column widths).
    fn configure_for_width(&mut self, _total_char_width: usize) {}

    /// Supplies viewport-intersecting diff ranges for inline byte highlighting.
    /// Implementations must reuse internal capacity so steady-state frames perform 0 allocations.
    fn set_diff_highlights(&mut self, _ranges: &[DiffHighlightRange]) {}

    /// Given a target file byte offset and column count, returns the exact byte
    /// offset where the containing display row/record starts.
    fn align_to_row_start(&self, offset: u64, cols: usize) -> u64 {
        if cols == 0 {
            return offset;
        }
        (offset / cols as u64) * cols as u64
    }

    /// Converts a 1D global byte offset into 2D local display coordinates `(row, col)`
    /// relative to the current viewport start offset.
    fn offset_to_local_coords(&self, offset: u64, view_start: u64, cols: usize) -> (usize, usize) {
        if cols == 0 || offset < view_start {
            return (0, 0);
        }
        let relative = (offset - view_start) as usize;
        (relative / cols, relative % cols)
    }

    /// Transforms raw viewport bytes into styled columns and internal structures.
    fn transform(
        &mut self,
        bytes: &[u8],
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()>;

    /// Returns `true` when this transformer benefits from a C-ABI v3 [`BackingReadHandle`]
    /// byte source during viewport transformation (zero overhead for built-in views).
    fn wants_byte_source(&self) -> bool {
        false
    }

    /// Row-bounded transform variant (used by renderers to avoid scanning unbounded lines).
    fn transform_bounded(
        &mut self,
        bytes: &[u8],
        cols: usize,
        _max_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        self.transform(bytes, cols, start_offset, cursor_offset, matches, active_match_idx)
    }

    /// Row-bounded transform variant supplying an optional random-access [`BackingReadHandle`]
    /// for C-ABI v3 plugins without breaking built-in `max_rows` semantics.
    #[allow(clippy::too_many_arguments)]
    fn transform_bounded_with_source(
        &mut self,
        bytes: &[u8],
        cols: usize,
        max_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
        source: Option<&BackingReadHandle>,
    ) -> crate::Result<()> {
        let _ = source;
        self.transform_bounded(
            bytes,
            cols,
            max_rows,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        )
    }

    /// Returns the total line count generated by the last transform pass.
    fn line_count(&self) -> usize;

    /// Fills a vector with styled `Span` instances for a given pane and line index.
    fn fill_pane_spans<'a>(
        &'a self,
        pane_idx: usize,
        line_idx: usize,
        theme: &Theme,
        out: &mut Vec<ratatui::text::Span<'a>>,
    ) {
        let _ = theme;
        if let Some(line) = self.get_pane_line(pane_idx, line_idx) {
            out.push(ratatui::text::Span::raw(line));
        }
    }

    /// Returns a specific line for a pane as an unstyled string slice.
    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;

    /// Returns the BAML-TOON format agent representation of the current viewport.
    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str;

    /// Invokes a plugin tool by name with JSON arguments.
    fn invoke_tool(&self, tool_name: &str, args_json: &str) -> crate::Result<String> {
        let _ = args_json;
        Err(crate::Error::InvalidOperation(format!(
            "Tool '{}' not implemented for transformer '{}'",
            tool_name,
            self.id()
        )))
    }
}

/// Concrete [`ViewTransformer`] that formats raw file bytes into parallel Address, Hex,
/// and Symbol text columns in a single pass.
#[derive(Debug, Clone)]
pub struct HexSymbolTransformer {
    /// Ordered active panes (Address, Hex, Symbol) defining column order.
    pub panes: Vec<PaneMetadata>,
    /// Bytes-per-row sizing strategy (`Pow2`, `Auto`, or `Fixed(n)`).
    pub width_mode: HexWidthMode,
    /// Adaptive address column layout matching available terminal width.
    pub address_layout: AddressLayout,
    /// Number of printable lines populated in the last `transform` pass.
    pub visible_rows: usize,
    /// Persistent flat buffer holding formatted address labels.
    pub address_buffer: String,
    /// Persistent flat buffer holding formatted hex byte pairs.
    pub hex_buffer: String,
    /// Persistent flat buffer holding escaped printable symbols.
    pub str_esc_buffer: String,
    /// Persistent flat buffer holding the serialized BAML-TOON representation.
    pub agent_buffer: String,
    /// Visual span descriptors for address pane.
    pub address_span_descriptors: Vec<SpanDescriptor>,
    /// Visual span descriptors for hex pane.
    pub hex_span_descriptors: Vec<SpanDescriptor>,
    /// Visual span descriptors for symbol pane.
    pub str_span_descriptors: Vec<SpanDescriptor>,
    /// `(start_descriptor_idx, end_descriptor_idx)` ranges into `address_span_descriptors`, one per line.
    pub address_line_span_ranges: Vec<(usize, usize)>,
    /// `(start_descriptor_idx, end_descriptor_idx)` ranges into `hex_span_descriptors`, one per line.
    pub hex_line_span_ranges: Vec<(usize, usize)>,
    /// `(start_descriptor_idx, end_descriptor_idx)` ranges into `str_span_descriptors`, one per line.
    pub str_line_span_ranges: Vec<(usize, usize)>,
    /// Sorted, merged active diff byte intervals `[start, end)` (NOT cleared by `clear_all()`).
    pub active_diff_ranges: Vec<(u64, u64)>,
    /// Sorted, merged inactive diff byte intervals `[start, end)` (NOT cleared by `clear_all()`).
    pub inactive_diff_ranges: Vec<(u64, u64)>,
}

fn decode_utf8_char(remaining: &[u8]) -> (char, usize) {
    let max_len = std::cmp::min(crate::config::HEX_ESCAPE_BYTE_LEN, remaining.len());
    for len in (1..=max_len).rev() {
        if let Ok(s) = std::str::from_utf8(&remaining[..len]) {
            if let Some(c) = s.chars().next() {
                if c.len_utf8() == len {
                    return (c, len);
                }
            }
        }
    }
    ('\u{FFFD}', 1)
}

fn get_control_replacement(ch: char) -> &'static str {
    if ch == '\t' {
        special_chars::TAB
    } else if ch == '\n' {
        special_chars::NEWLINE
    } else if ch == '\r' {
        special_chars::CR
    } else if ch.is_control() {
        let code = ch as usize;
        if code < special_chars::CONTROL_PICTURES.len() {
            special_chars::CONTROL_PICTURES[code]
        } else {
            special_chars::OTHER
        }
    } else if crate::buffered_file::is_bidi_or_zero_width(ch)
        || UnicodeWidthChar::width(ch) == Some(0)
    {
        special_chars::OTHER
    } else {
        ""
    }
}

impl Default for HexSymbolTransformer {
    fn default() -> Self {
        Self::new()
    }
}

impl HexSymbolTransformer {
    pub fn new() -> Self {
        use crate::config::layout_consts::{
            ADDRESS_WIDTH_CHAR, BYTES_PER_CHAR_FACTOR, HEX_BYTE_STR_STRIDE,
        };

        let address_pane = PaneMetadata {
            id: Cow::Borrowed(PANE_ID_ADDRESS),
            header: Cow::Borrowed(PANE_ID_ADDRESS),
            suggested_width: PaneWidth::Fixed(ADDRESS_WIDTH_CHAR as usize),
            kind: PaneKind::Header,
            worst_case_chars_per_row: |_cols| ADDRESS_WIDTH_CHAR as usize,
        };

        let hex_pane = PaneMetadata {
            id: Cow::Borrowed(PANE_ID_HEX),
            header: Cow::Borrowed(PANE_ID_HEX),
            suggested_width: PaneWidth::Proportional(BYTES_PER_CHAR_FACTOR),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| cols * HEX_BYTE_STR_STRIDE,
        };

        let symbol_pane = PaneMetadata {
            id: Cow::Borrowed(PANE_ID_SYMBOL),
            header: Cow::Borrowed(PANE_ID_SYMBOL),
            suggested_width: PaneWidth::Proportional(1),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| cols * (BYTES_PER_CHAR_FACTOR as usize * 2),
        };

        HexSymbolTransformer {
            panes: vec![address_pane, hex_pane, symbol_pane],
            width_mode: HexWidthMode::default(),
            address_layout: AddressLayout::FULL_RANGE_64,
            visible_rows: 0,
            address_buffer: String::new(),
            hex_buffer: String::new(),
            str_esc_buffer: String::new(),
            agent_buffer: String::new(),
            address_span_descriptors: Vec::new(),
            hex_span_descriptors: Vec::new(),
            str_span_descriptors: Vec::new(),
            address_line_span_ranges: Vec::new(),
            hex_line_span_ranges: Vec::new(),
            str_line_span_ranges: Vec::new(),
            active_diff_ranges: Vec::new(),
            inactive_diff_ranges: Vec::new(),
        }
    }

    pub fn with_width_mode(width_mode: HexWidthMode) -> Self {
        let mut transformer = Self::new();
        transformer.width_mode = width_mode;
        transformer
    }

    pub fn set_width_mode(&mut self, width_mode: HexWidthMode) {
        self.width_mode = width_mode;
    }

    /// Clears all internal persistent buffers and descriptor vectors.
    pub fn clear_all(&mut self) {
        self.visible_rows = 0;
        self.address_buffer.clear();
        self.hex_buffer.clear();
        self.str_esc_buffer.clear();
        self.agent_buffer.clear();
        self.address_span_descriptors.clear();
        self.hex_span_descriptors.clear();
        self.str_span_descriptors.clear();
        self.address_line_span_ranges.clear();
        self.hex_line_span_ranges.clear();
        self.str_line_span_ranges.clear();
    }

    fn reserve_capacities(&mut self, bytes_len: usize, cols: usize, lines: usize) {
        use crate::config::layout_consts::{
            ADDRESS_WIDTH_CHAR, BYTES_PER_CHAR_FACTOR, HEX_BYTE_STR_STRIDE,
        };

        let required_address_cap = lines * (ADDRESS_WIDTH_CHAR as usize);
        let required_hex_cap = bytes_len * (HEX_BYTE_STR_STRIDE + 2);
        let required_str_cap = bytes_len * (BYTES_PER_CHAR_FACTOR as usize * 2);

        let dpl = self.panes.len();
        let wcl: usize = self
            .panes
            .iter()
            .map(|p| (p.worst_case_chars_per_row)(cols))
            .sum();
        let row_cap = wcl * 2 + dpl * 2 + dpl + 2;
        let buffer_bound = (required_address_cap + required_hex_cap + required_str_cap) * 2
            + lines * (dpl * 2 + dpl + 2);
        let required_agent_cap = (lines * row_cap).max(buffer_bound)
            + crate::config::TOON_VIEWPORT_HEADER_RESERVE_BYTES;

        if required_address_cap > self.address_buffer.capacity() {
            self.address_buffer.reserve(required_address_cap.saturating_sub(self.address_buffer.len()));
        }
        if required_hex_cap > self.hex_buffer.capacity() {
            self.hex_buffer.reserve(required_hex_cap.saturating_sub(self.hex_buffer.len()));
        }
        if required_str_cap > self.str_esc_buffer.capacity() {
            self.str_esc_buffer.reserve(required_str_cap.saturating_sub(self.str_esc_buffer.len()));
        }
        if required_agent_cap > self.agent_buffer.capacity() {
            self.agent_buffer.reserve(required_agent_cap.saturating_sub(self.agent_buffer.len()));
        }

        if lines > self.address_line_span_ranges.capacity() {
            self.address_line_span_ranges.reserve(lines.saturating_sub(self.address_line_span_ranges.len()));
        }
        if lines > self.hex_line_span_ranges.capacity() {
            self.hex_line_span_ranges.reserve(lines.saturating_sub(self.hex_line_span_ranges.len()));
        }
        if lines > self.str_line_span_ranges.capacity() {
            self.str_line_span_ranges.reserve(lines.saturating_sub(self.str_line_span_ranges.len()));
        }

        if lines > self.address_span_descriptors.capacity() {
            self.address_span_descriptors.reserve(lines.saturating_sub(self.address_span_descriptors.len()));
        }
        let est_descriptors = bytes_len * 2;
        if est_descriptors > self.hex_span_descriptors.capacity() {
            self.hex_span_descriptors.reserve(est_descriptors.saturating_sub(self.hex_span_descriptors.len()));
        }
        if est_descriptors > self.str_span_descriptors.capacity() {
            self.str_span_descriptors.reserve(est_descriptors.saturating_sub(self.str_span_descriptors.len()));
        }
        if self.active_diff_ranges.capacity() < DIFF_RANGES_INIT_CAP {
            self.active_diff_ranges
                .reserve(DIFF_RANGES_INIT_CAP.saturating_sub(self.active_diff_ranges.len()));
        }
        if self.inactive_diff_ranges.capacity() < DIFF_RANGES_INIT_CAP {
            self.inactive_diff_ranges
                .reserve(DIFF_RANGES_INIT_CAP.saturating_sub(self.inactive_diff_ranges.len()));
        }
    }

    fn write_baml_header(
        &mut self,
        bytes_len: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        crate::toon::write_viewport_toon_header(
            &mut self.agent_buffer,
            &self.panes,
            self.visible_rows,
            bytes_len,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );
    }

    fn transform_rows_and_panes(
        &mut self,
        bytes: &[u8],
        lines: usize,
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        for row in 0..lines {
            self.transform_single_hex_row(
                bytes,
                row,
                cols,
                start_offset,
                cursor_offset,
                matches,
                active_match_idx,
            );
        }
    }

    fn transform_single_hex_row(
        &mut self,
        bytes: &[u8],
        row: usize,
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        let row_start_byte = row * cols;
        let row_end_byte = std::cmp::min(row_start_byte + cols, bytes.len());
        let abs_start = start_offset.saturating_add(row_start_byte as u64);
        let row_len = row_end_byte - row_start_byte;

        let addr_lo = self.address_buffer.len();
        self.address_layout
            .format_row(&mut self.address_buffer, abs_start, row_len);
        let addr_hi = self.address_buffer.len();

        let addr_desc_start = self.address_span_descriptors.len();
        self.address_span_descriptors.push(SpanDescriptor {
            token: SpanToken::Address,
            start: addr_lo,
            end: addr_hi,
        });
        let addr_desc_end = self.address_span_descriptors.len();
        self.address_line_span_ranges.push((addr_desc_start, addr_desc_end));

        let hex_row_start_char = self.hex_buffer.len();
        let str_row_start_char = self.str_esc_buffer.len();

        let hex_desc_start = self.hex_span_descriptors.len();
        let str_desc_start = self.str_span_descriptors.len();

        let mut str_byte_idx = row_start_byte;
        while str_byte_idx < row_end_byte {
            let byte_in_row_idx = str_byte_idx - row_start_byte;
            str_byte_idx = self.transform_hex_char_token(
                bytes,
                byte_in_row_idx,
                str_byte_idx,
                row_end_byte,
                row_start_byte,
                start_offset,
                cursor_offset,
                matches,
                active_match_idx,
            );
        }

        let hex_desc_end = self.hex_span_descriptors.len();
        let str_desc_end = self.str_span_descriptors.len();

        self.hex_line_span_ranges.push((hex_desc_start, hex_desc_end));
        self.str_line_span_ranges.push((str_desc_start, str_desc_end));

        let hex_row_end_char = self.hex_buffer.len();
        let str_row_end_char = self.str_esc_buffer.len();

        let mut w = crate::toon::ToonWriter::new(&mut self.agent_buffer);
        w.push_raw("  ");
        w.write_cell_str(&self.address_buffer[addr_lo..addr_hi]);
        w.push_char('\t');
        w.write_cell_str(&self.hex_buffer[hex_row_start_char..hex_row_end_char]);
        w.push_char('\t');
        w.write_cell_str(&self.str_esc_buffer[str_row_start_char..str_row_end_char]);
        w.push_char('\n');
    }

    fn append_formatted_hex_byte(
        &mut self,
        b: u8,
        byte_in_row_idx: usize,
        row_len: usize,
    ) -> (usize, usize) {
        let hex_b_start = self.hex_buffer.len();
        let _ = write!(self.hex_buffer, "{:02x}", b);

        let step = (crate::config::layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize).max(1);
        if byte_in_row_idx + 1 < row_len {
            if (byte_in_row_idx + 1) % step == 0 {
                self.hex_buffer.push_str("  ");
            } else {
                self.hex_buffer.push(' ');
            }
        }
        let hex_b_end = self.hex_buffer.len();
        (hex_b_start, hex_b_end)
    }

    #[inline]
    fn intervals_contain(sorted_merged: &[(u64, u64)], offset: u64) -> bool {
        if sorted_merged.is_empty() {
            return false;
        }
        let idx = sorted_merged.partition_point(|&(start, _)| start <= offset);
        idx > 0 && offset < sorted_merged[idx - 1].1
    }

    #[inline]
    fn classify_diff_offset(&self, abs_byte_offset: u64) -> Option<SpanToken> {
        if Self::intervals_contain(&self.active_diff_ranges, abs_byte_offset) {
            return Some(SpanToken::ActiveDiffByte);
        }
        if Self::intervals_contain(&self.inactive_diff_ranges, abs_byte_offset) {
            return Some(SpanToken::DiffByte);
        }
        None
    }

    #[inline]
    fn classify_search_match(
        abs_byte_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> Option<SpanToken> {
        if let Some(m) = active_match_idx.and_then(|idx| matches.get(idx)) {
            if abs_byte_offset >= m.start && abs_byte_offset < m.end {
                return Some(SpanToken::ActiveSearchMatch);
            }
        }
        if matches
            .iter()
            .any(|m| abs_byte_offset >= m.start && abs_byte_offset < m.end)
        {
            return Some(SpanToken::SearchMatch);
        }
        None
    }

    fn determine_byte_tokens(
        &self,
        b: u8,
        ch: char,
        abs_byte_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> (SpanToken, SpanToken) {
        use crate::buffered_file::{classify_byte, get_special_char_replacement};

        if abs_byte_offset == cursor_offset {
            return (SpanToken::Cursor, SpanToken::Cursor);
        }

        if let Some(match_tok) = Self::classify_search_match(abs_byte_offset, matches, active_match_idx) {
            (match_tok, match_tok)
        } else if let Some(dt) = self.classify_diff_offset(abs_byte_offset) {
            (dt, dt)
        } else {
            let cat = classify_byte(b);
            let hex_tok = SpanToken::Byte(cat);
            let str_tok = match get_special_char_replacement(ch) {
                Some(_) => {
                    if b == 0 {
                        SpanToken::SpecialChar(SpecialCharKind::Null)
                    } else if b.is_ascii_control() {
                        SpanToken::SpecialChar(SpecialCharKind::Control)
                    } else {
                        SpanToken::SpecialChar(SpecialCharKind::Other)
                    }
                }
                None if UnicodeWidthChar::width(ch) != Some(1) => {
                    SpanToken::SpecialChar(SpecialCharKind::Other)
                }
                None => SpanToken::Byte(cat),
            };
            (hex_tok, str_tok)
        }
    }

    fn transform_hex_char_token(
        &mut self,
        bytes: &[u8],
        byte_in_row_idx: usize,
        mut str_byte_idx: usize,
        row_end_byte: usize,
        row_start_byte: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> usize {
        use crate::buffered_file::get_special_char_replacement;

        let (ch, ch_len) = decode_utf8_char(&bytes[str_byte_idx..]);
        let abs_byte_offset = start_offset.saturating_add(str_byte_idx as u64);
        let b = bytes[str_byte_idx];

        let row_len = row_end_byte - row_start_byte;
        let (hex_b_start, hex_b_end) = self.append_formatted_hex_byte(b, byte_in_row_idx, row_len);

        let str_b_start = self.str_esc_buffer.len();
        match get_special_char_replacement(ch) {
            Some(rep) => self.str_esc_buffer.push_str(rep),
            None if UnicodeWidthChar::width(ch) == Some(1) => self.str_esc_buffer.push(ch),
            None => self.str_esc_buffer.push_str(special_chars::OTHER),
        }
        let str_b_end = self.str_esc_buffer.len();

        let (token, str_token) = self.determine_byte_tokens(
            b,
            ch,
            abs_byte_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );

        self.hex_span_descriptors.push(SpanDescriptor {
            token,
            start: hex_b_start,
            end: hex_b_end,
        });

        self.str_span_descriptors.push(SpanDescriptor {
            token: str_token,
            start: str_b_start,
            end: str_b_end,
        });

        str_byte_idx += 1;

        for _ in 1..ch_len {
            if str_byte_idx < row_end_byte {
                let cont_byte_in_row_idx = str_byte_idx - row_start_byte;
                str_byte_idx = self.transform_continuation_byte(
                    bytes,
                    cont_byte_in_row_idx,
                    row_len,
                    str_byte_idx,
                    start_offset,
                    cursor_offset,
                    matches,
                    active_match_idx,
                );
            }
        }

        str_byte_idx
    }

    fn transform_continuation_byte(
        &mut self,
        bytes: &[u8],
        byte_in_row_idx: usize,
        row_len: usize,
        str_byte_idx: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> usize {
        let cont_abs_offset = start_offset.saturating_add(str_byte_idx as u64);
        let cont_b = bytes[str_byte_idx];

        let (cont_hex_start, cont_hex_end) =
            self.append_formatted_hex_byte(cont_b, byte_in_row_idx, row_len);
        let cont_str_start = self.str_esc_buffer.len();
        self.str_esc_buffer.push_str(special_chars::CONTINUATION);
        let cont_str_end = self.str_esc_buffer.len();

        let token = if cont_abs_offset == cursor_offset {
            SpanToken::Cursor
        } else if let Some(match_tok) =
            Self::classify_search_match(cont_abs_offset, matches, active_match_idx)
        {
            match_tok
        } else if let Some(diff_tok) = self.classify_diff_offset(cont_abs_offset) {
            diff_tok
        } else {
            SpanToken::SpecialChar(SpecialCharKind::Continuation)
        };

        self.hex_span_descriptors.push(SpanDescriptor {
            token,
            start: cont_hex_start,
            end: cont_hex_end,
        });

        self.str_span_descriptors.push(SpanDescriptor {
            token,
            start: cont_str_start,
            end: cont_str_end,
        });

        str_byte_idx + 1
    }
}

fn hex_pane_inner_width(cols: usize, step: usize) -> usize {
    let hex_sections = cols.div_ceil(step);
    let hex_separators = hex_sections.saturating_sub(1);
    (cols * crate::config::layout_consts::HEX_BYTE_STR_STRIDE)
        + cols.saturating_sub(1)
        + hex_separators
}

fn hex_data_outer_width(cols: usize, step: usize) -> usize {
    let hex_outer = hex_pane_inner_width(cols, step) + 1;
    let symbol_outer = cols + 1;
    hex_outer + symbol_outer
}

fn coalesce_sorted_intervals(intervals: &mut Vec<(u64, u64)>) {
    if intervals.len() <= 1 {
        return;
    }
    intervals.sort_unstable_by_key(|&(start, end)| (start, end));
    let mut write = 0usize;
    for read in 1..intervals.len() {
        let (s, e) = intervals[read];
        if s <= intervals[write].1 {
            intervals[write].1 = intervals[write].1.max(e);
        } else {
            write += 1;
            intervals[write] = (s, e);
        }
    }
    intervals.truncate(write + 1);
}

impl ViewTransformer for HexSymbolTransformer {
    fn clone_box(&self) -> Box<dyn ViewTransformer + 'static> {
        Box::new(HexSymbolTransformer {
            panes: self.panes.clone(),
            width_mode: self.width_mode,
            address_layout: self.address_layout,
            visible_rows: 0,
            address_buffer: String::with_capacity(self.address_buffer.capacity()),
            hex_buffer: String::with_capacity(self.hex_buffer.capacity()),
            str_esc_buffer: String::with_capacity(self.str_esc_buffer.capacity()),
            agent_buffer: String::with_capacity(self.agent_buffer.capacity()),
            address_span_descriptors: Vec::with_capacity(self.address_span_descriptors.capacity()),
            hex_span_descriptors: Vec::with_capacity(self.hex_span_descriptors.capacity()),
            str_span_descriptors: Vec::with_capacity(self.str_span_descriptors.capacity()),
            address_line_span_ranges: Vec::with_capacity(self.address_line_span_ranges.capacity()),
            hex_line_span_ranges: Vec::with_capacity(self.hex_line_span_ranges.capacity()),
            str_line_span_ranges: Vec::with_capacity(self.str_line_span_ranges.capacity()),
            active_diff_ranges: Vec::with_capacity(self.active_diff_ranges.capacity()),
            inactive_diff_ranges: Vec::with_capacity(self.inactive_diff_ranges.capacity()),
        })
    }

    fn id(&self) -> &str {
        TRANSFORMER_ID_HEX_SYMBOL
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.panes
    }

    fn configure_for_width(&mut self, total_char_width: usize) {
        self.address_layout = AddressLayout::for_width(total_char_width);
    }

    fn set_diff_highlights(&mut self, ranges: &[DiffHighlightRange]) {
        self.active_diff_ranges.clear();
        self.inactive_diff_ranges.clear();
        if ranges.is_empty() {
            return;
        }
        let mut active_count = 0usize;
        let mut inactive_count = 0usize;
        for r in ranges {
            if r.start < r.end {
                if r.active {
                    active_count += 1;
                } else {
                    inactive_count += 1;
                }
            }
        }
        if self.active_diff_ranges.capacity() < active_count {
            let target = active_count.max(DIFF_RANGES_INIT_CAP);
            self.active_diff_ranges.reserve(target);
        }
        if self.inactive_diff_ranges.capacity() < inactive_count {
            let target = inactive_count.max(DIFF_RANGES_INIT_CAP);
            self.inactive_diff_ranges.reserve(target);
        }
        for r in ranges {
            if r.start < r.end {
                if r.active {
                    self.active_diff_ranges.push((r.start, r.end));
                } else {
                    self.inactive_diff_ranges.push((r.start, r.end));
                }
            }
        }
        coalesce_sorted_intervals(&mut self.active_diff_ranges);
        coalesce_sorted_intervals(&mut self.inactive_diff_ranges);
    }

    fn calculate_cols(&self, total_char_width: usize) -> usize {
        if total_char_width == 0 {
            return 0;
        }
        let max_bytes = crate::config::HARD_MAX_HEX_WIDTH;
        let min_clamp = crate::config::layout_consts::HEX_MIN_BYTES_CLAMP;
        if let HexWidthMode::Fixed(n) = self.width_mode {
            return n.clamp(min_clamp, max_bytes);
        }

        let addr_layout = AddressLayout::for_width(total_char_width);
        let available = total_char_width.saturating_sub(addr_layout.outer_width);
        let step = (crate::config::layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize).max(1);

        match self.width_mode {
            HexWidthMode::Pow2 => {
                let mut best = min_clamp;
                let mut candidate = min_clamp;
                while candidate <= max_bytes {
                    if hex_data_outer_width(candidate, step) <= available {
                        best = candidate;
                    } else {
                        break;
                    }
                    candidate = candidate.saturating_mul(2);
                }
                best
            }
            HexWidthMode::Auto => {
                let mut best = min_clamp;
                let mut candidate = step;
                while candidate <= max_bytes {
                    if hex_data_outer_width(candidate, step) <= available {
                        best = candidate;
                        candidate += step;
                    } else {
                        break;
                    }
                }
                best
            }
            HexWidthMode::Fixed(n) => n.clamp(min_clamp, max_bytes),
        }
    }

    fn pane_widths(&self, cols: usize) -> Vec<usize> {
        let addr_w = self.address_layout.inner_width;
        if cols == 0 {
            return vec![addr_w, 0, 0];
        }
        let step = (crate::config::layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize).max(1);
        vec![addr_w, hex_pane_inner_width(cols, step), cols]
    }

    fn pane_widths_for_width(&self, cols: usize, total_char_width: usize) -> Vec<usize> {
        let addr_w = AddressLayout::for_width(total_char_width).inner_width;
        if cols == 0 {
            return vec![addr_w, 0, 0];
        }
        let step = (crate::config::layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize).max(1);
        vec![addr_w, hex_pane_inner_width(cols, step), cols]
    }

    fn transform(
        &mut self,
        bytes: &[u8],
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        if cols == 0 {
            self.clear_all();
            return Ok(());
        }
        if bytes.is_empty() {
            self.clear_all();
            self.write_baml_header(0, start_offset, cursor_offset, matches, active_match_idx);
            return Ok(());
        }

        self.clear_all();

        let lines = bytes.len().div_ceil(cols);
        self.visible_rows = lines;

        self.reserve_capacities(bytes.len(), cols, lines);
        self.write_baml_header(bytes.len(), start_offset, cursor_offset, matches, active_match_idx);
        self.transform_rows_and_panes(
            bytes,
            lines,
            cols,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );

        Ok(())
    }

    fn transform_bounded(
        &mut self,
        bytes: &[u8],
        cols: usize,
        max_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        if max_rows == 0 {
            self.clear_all();
            return Ok(());
        }
        let cap = cols.saturating_mul(max_rows);
        let bounded = &bytes[..bytes.len().min(cap)];
        self.transform(
            bounded,
            cols,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        )
    }

    fn line_count(&self) -> usize {
        self.visible_rows
    }

    fn fill_pane_spans<'a>(
        &'a self,
        pane_idx: usize,
        line_idx: usize,
        theme: &Theme,
        out: &mut Vec<ratatui::text::Span<'a>>,
    ) {
        let (buf, descriptors, ranges) = match pane_idx {
            0 => (&self.address_buffer, &self.address_span_descriptors, &self.address_line_span_ranges),
            1 => (&self.hex_buffer, &self.hex_span_descriptors, &self.hex_line_span_ranges),
            2 => (&self.str_esc_buffer, &self.str_span_descriptors, &self.str_line_span_ranges),
            _ => return,
        };

        if let Some(&(s, e)) = ranges.get(line_idx) {
            if let Some(slice) = descriptors.get(s..e) {
                for desc in slice {
                    if let Some(text_slice) = buf.get(desc.start..desc.end) {
                        out.push(ratatui::text::Span::styled(
                            text_slice,
                            desc.token.to_style(theme),
                        ));
                    }
                }
            }
        }
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let (buf, descriptors, ranges) = match pane_idx {
            0 => (&self.address_buffer, &self.address_span_descriptors, &self.address_line_span_ranges),
            1 => (&self.hex_buffer, &self.hex_span_descriptors, &self.hex_line_span_ranges),
            2 => (&self.str_esc_buffer, &self.str_span_descriptors, &self.str_line_span_ranges),
            _ => return None,
        };

        if line_idx >= ranges.len() {
            return None;
        }

        let (s, e) = ranges[line_idx];
        if s >= e {
            return Some("");
        }

        let start_byte = descriptors[s].start;
        let end_byte = descriptors[e - 1].end;
        Some(&buf[start_byte..end_byte])
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        &self.agent_buffer
    }
}

/// Concrete [`ViewTransformer`] visualizer formatting raw plaintext lines with aligned
/// line numbers, control picture replacements (␀, ␊, ␍), soft wrapping at character
/// boundaries, search match highlights, reversed cursor styling, zero-allocation
/// fill_pane_spans, and pre-formatted MCP BAML-TOON tables.
#[derive(Debug, Clone)]
pub struct PlainTextTransformer {
    pub panes: Vec<PaneMetadata>,
    pub visible_rows: usize,
    pub line_buffer: String,
    pub text_buffer: String,
    pub agent_buffer: String,
    pub text_span_descriptors: Vec<SpanDescriptor>,
    pub line_line_span_ranges: Vec<(usize, usize)>,
    pub text_line_span_ranges: Vec<(usize, usize)>,
    pub line_boundaries: Vec<(usize, usize)>,
    pub text_boundaries: Vec<(usize, usize)>,
    pub segments: Vec<(usize, usize)>,
}

impl Default for PlainTextTransformer {
    fn default() -> Self {
        Self::new()
    }
}

impl PlainTextTransformer {
    pub fn new() -> Self {
        use crate::config::{PaneKind, PaneMetadata, PaneWidth};
        use crate::config::layout_consts::ADDRESS_WIDTH_CHAR;

        let line_num_pane = PaneMetadata {
            id: Cow::Borrowed(PANE_ID_LINE_NUM),
            header: Cow::Borrowed("line"),
            suggested_width: PaneWidth::Fixed(ADDRESS_WIDTH_CHAR as usize),
            kind: PaneKind::Header,
            worst_case_chars_per_row: |_cols| ADDRESS_WIDTH_CHAR as usize,
        };

        let content_pane = PaneMetadata {
            id: Cow::Borrowed(PANE_ID_CONTENT),
            header: Cow::Borrowed("content"),
            suggested_width: PaneWidth::Proportional(1),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| {
                cols * (crate::config::layout_consts::BYTES_PER_CHAR_FACTOR as usize * 2)
            },
        };

        PlainTextTransformer {
            panes: vec![line_num_pane, content_pane],
            visible_rows: 0,
            line_buffer: String::new(),
            text_buffer: String::new(),
            agent_buffer: String::new(),
            text_span_descriptors: Vec::new(),
            line_line_span_ranges: Vec::new(),
            text_line_span_ranges: Vec::new(),
            line_boundaries: Vec::new(),
            text_boundaries: Vec::new(),
            segments: Vec::new(),
        }
    }

    pub fn clear_all(&mut self) {
        self.visible_rows = 0;
        self.line_buffer.clear();
        self.text_buffer.clear();
        self.agent_buffer.clear();
        self.text_span_descriptors.clear();
        self.line_line_span_ranges.clear();
        self.text_line_span_ranges.clear();
        self.line_boundaries.clear();
        self.text_boundaries.clear();
        self.segments.clear();
    }

    pub fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        let _ = <Self as ViewTransformer>::transform(
            self,
            bytes,
            cols,
            start_offset,
            start_offset,
            &[],
            None,
        );
    }

    /// Transforms at most `max_lines` wrapped plain-text rows from `bytes` without
    /// scanning unbounded trailing lines (prevents OOM/latency spikes on newline-dense files).
    pub fn transform_bounded_lines(
        &mut self,
        bytes: &[u8],
        cols: usize,
        max_lines: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        if cols == 0 || max_lines == 0 {
            self.clear_all();
            return Ok(());
        }
        if bytes.is_empty() {
            self.clear_all();
            self.write_plain_text_baml_header(0, start_offset, cursor_offset, matches, active_match_idx);
            return Ok(());
        }
        self.clear_all();
        let consumed_end = self.compute_segments_bounded(bytes, cols, Some(max_lines));
        let visible_rows = self.segments.len();
        self.visible_rows = visible_rows;

        let slice = &bytes[..consumed_end];
        self.reserve_plain_text_capacities(slice.len(), cols, visible_rows);
        self.write_plain_text_baml_header(
            slice.len(),
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );
        self.process_plain_text_rows(
            slice,
            cols,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );
        Ok(())
    }

    fn display_width_at_offset(remaining: &[u8]) -> (usize, usize) {
        let (ch, ch_len) = decode_utf8_char(remaining);
        let width = if !get_control_replacement(ch).is_empty() {
            1
        } else {
            UnicodeWidthChar::width(ch).unwrap_or(1).max(1)
        };
        (ch_len, width)
    }

    fn compute_segments_bounded(
        &mut self,
        bytes: &[u8],
        cols: usize,
        max_lines: Option<usize>,
    ) -> usize {
        let mut segment_start = 0;
        let mut col_width = 0;
        let mut just_wrapped = false;
        let mut current_byte_idx = 0;

        while current_byte_idx < bytes.len() {
            if max_lines.is_some_and(|limit| self.segments.len() >= limit) {
                return current_byte_idx;
            }
            if bytes[current_byte_idx] == b'\n' {
                if !just_wrapped {
                    self.segments.push((segment_start, current_byte_idx));
                }
                segment_start = current_byte_idx + 1;
                col_width = 0;
                just_wrapped = false;
                current_byte_idx += 1;
                continue;
            }

            let (ch_len, ch_w) = Self::display_width_at_offset(&bytes[current_byte_idx..]);
            if cols > 0 && col_width > 0 && col_width + ch_w > cols {
                self.segments.push((segment_start, current_byte_idx));
                segment_start = current_byte_idx;
                col_width = 0;
                just_wrapped = true;
                continue;
            }

            col_width += ch_w;
            if cols > 0 && col_width >= cols {
                self.segments.push((segment_start, current_byte_idx + ch_len));
                current_byte_idx += ch_len;
                segment_start = current_byte_idx;
                col_width = 0;
                just_wrapped = true;
            } else {
                current_byte_idx += ch_len;
                just_wrapped = false;
            }
        }

        let under_limit = max_lines.is_none_or(|limit| self.segments.len() < limit);
        if under_limit
            && (segment_start < bytes.len()
                || (segment_start == bytes.len() && bytes.last().copied() == Some(b'\n')))
        {
            self.segments.push((segment_start, bytes.len()));
        }
        bytes.len()
    }

    fn reserve_plain_text_capacities(&mut self, bytes_len: usize, cols: usize, visible_rows: usize) {
        let required_line_cap =
            visible_rows * (crate::config::layout_consts::ADDRESS_WIDTH_CHAR as usize);
        let required_text_cap =
            bytes_len * (crate::config::layout_consts::BYTES_PER_CHAR_FACTOR as usize * 2);

        let dpl = self.panes.len();
        let mut worst_case_chars_per_line = 0;
        for pane in &self.panes {
            worst_case_chars_per_line += (pane.worst_case_chars_per_row)(cols);
        }
        let row_cap = worst_case_chars_per_line * 2 + dpl * 2 + dpl + 2;
        let buffer_bound = (required_line_cap + required_text_cap) * 2
            + visible_rows * (dpl * 2 + dpl + 2);
        let required_agent_cap = (visible_rows * row_cap).max(buffer_bound)
            + crate::config::TOON_VIEWPORT_HEADER_RESERVE_BYTES;

        if required_line_cap > self.line_buffer.capacity() {
            self.line_buffer
                .reserve(required_line_cap.saturating_sub(self.line_buffer.len()));
        }
        if required_text_cap > self.text_buffer.capacity() {
            self.text_buffer
                .reserve(required_text_cap.saturating_sub(self.text_buffer.len()));
        }
        if required_agent_cap > self.agent_buffer.capacity() {
            self.agent_buffer
                .reserve(required_agent_cap.saturating_sub(self.agent_buffer.len()));
        }
        let est_descriptors = visible_rows * crate::config::HEX_ESCAPE_BYTE_LEN;
        if est_descriptors > self.text_span_descriptors.capacity() {
            self.text_span_descriptors
                .reserve(est_descriptors.saturating_sub(self.text_span_descriptors.len()));
        }
        if visible_rows > self.line_line_span_ranges.capacity() {
            self.line_line_span_ranges
                .reserve(visible_rows.saturating_sub(self.line_line_span_ranges.len()));
        }
        if visible_rows > self.text_line_span_ranges.capacity() {
            self.text_line_span_ranges
                .reserve(visible_rows.saturating_sub(self.text_line_span_ranges.len()));
        }
        if visible_rows > self.line_boundaries.capacity() {
            self.line_boundaries
                .reserve(visible_rows.saturating_sub(self.line_boundaries.len()));
        }
        if visible_rows > self.text_boundaries.capacity() {
            self.text_boundaries
                .reserve(visible_rows.saturating_sub(self.text_boundaries.len()));
        }

        self.line_buffer.clear();
        self.text_buffer.clear();
        self.agent_buffer.clear();
        self.text_span_descriptors.clear();
        self.line_line_span_ranges.clear();
        self.text_line_span_ranges.clear();
        self.line_boundaries.clear();
        self.text_boundaries.clear();
    }

    fn write_plain_text_baml_header(
        &mut self,
        bytes_len: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        crate::toon::write_viewport_toon_header(
            &mut self.agent_buffer,
            &self.panes,
            self.visible_rows,
            bytes_len,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        );
    }

    fn process_plain_text_rows(
        &mut self,
        bytes: &[u8],
        _cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        let mut logical_line: usize = 1;
        for i in 0..self.segments.len() {
            let (s, e) = self.segments[i];
            let is_wrapped = i > 0 && s > 0 && bytes[s - 1] != b'\n';
            if i > 0 && !is_wrapped {
                logical_line += 1;
            }
            self.process_single_plain_text_row(
                bytes,
                logical_line,
                is_wrapped,
                s,
                e,
                start_offset,
                cursor_offset,
                matches,
                active_match_idx,
            );
            if let (Some(&(ln_s, ln_e)), Some(&(tx_s, tx_e))) =
                (self.line_boundaries.get(i), self.text_boundaries.get(i))
            {
                let mut w = crate::toon::ToonWriter::new(&mut self.agent_buffer);
                w.push_raw("  ");
                w.write_cell_str(&self.line_buffer[ln_s..ln_e]);
                w.push_char('\t');
                w.write_cell_str(&self.text_buffer[tx_s..tx_e]);
                w.push_char('\n');
            }
        }
    }

    fn process_single_plain_text_row(
        &mut self,
        bytes: &[u8],
        logical_line: usize,
        is_wrapped: bool,
        s: usize,
        e: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        let line_num_start_byte = self.line_buffer.len();
        if is_wrapped {
            let _ = write!(&mut self.line_buffer, "·");
        } else {
            let _ = write!(&mut self.line_buffer, "{}", logical_line);
        }
        let line_num_end_byte = self.line_buffer.len();
        self.line_line_span_ranges.push((line_num_start_byte, line_num_end_byte));
        self.line_boundaries.push((line_num_start_byte, line_num_end_byte));

        let line_text_start_byte = self.text_buffer.len();
        let line_span_start_idx = self.text_span_descriptors.len();

        let mut byte_idx = s;
        while byte_idx < e {
            byte_idx = self.process_plain_text_char(
                bytes,
                byte_idx,
                e,
                start_offset,
                cursor_offset,
                matches,
                active_match_idx,
            );
        }

        let line_span_end_idx = self.text_span_descriptors.len();
        let line_text_end_byte = self.text_buffer.len();
        self.text_line_span_ranges.push((line_span_start_idx, line_span_end_idx));
        self.text_boundaries.push((line_text_start_byte, line_text_end_byte));


    }

    fn process_plain_text_char(
        &mut self,
        bytes: &[u8],
        byte_idx: usize,
        e: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> usize {
        use crate::buffered_file::classify_byte;

        let (ch, ch_len) = decode_utf8_char(&bytes[byte_idx..e]);
        let file_offset = start_offset.saturating_add(byte_idx as u64);

        let is_active_match = active_match_idx
            .and_then(|idx| matches.get(idx))
            .is_some_and(|m| file_offset >= m.start && file_offset < m.end);

        let is_match = is_active_match
            || matches
                .iter()
                .any(|m| file_offset >= m.start && file_offset < m.end);

        let repl = get_control_replacement(ch);

        let is_cursor =
            (file_offset..file_offset.saturating_add(ch_len as u64)).contains(&cursor_offset);
        let token = if is_cursor {
            SpanToken::Cursor
        } else if is_active_match {
            SpanToken::ActiveSearchMatch
        } else if is_match {
            SpanToken::SearchMatch
        } else if !repl.is_empty() {
            let b = bytes[byte_idx];
            if b == 0 {
                SpanToken::SpecialChar(SpecialCharKind::Null)
            } else if b.is_ascii_control() {
                SpanToken::SpecialChar(SpecialCharKind::Control)
            } else {
                SpanToken::SpecialChar(SpecialCharKind::Other)
            }
        } else {
            let b = bytes[byte_idx];
            SpanToken::Byte(classify_byte(b))
        };

        let char_start = self.text_buffer.len();
        if !repl.is_empty() {
            self.text_buffer.push_str(repl);
        } else {
            self.text_buffer.push(ch);
        }
        let char_end = self.text_buffer.len();

        self.text_span_descriptors.push(SpanDescriptor {
            token,
            start: char_start,
            end: char_end,
        });

        byte_idx + ch_len
    }

    fn fill_line_num_spans<'a>(&'a self, line_idx: usize, theme: &Theme, out: &mut Vec<ratatui::text::Span<'a>>) {
        let Some(&(start, end)) = self.line_line_span_ranges.get(line_idx) else { return; };
        if start <= end && end <= self.line_buffer.len() {
            let line_str = &self.line_buffer[start..end];
            out.push(ratatui::text::Span::styled(
                line_str,
                SpanToken::LineNum.to_style(theme),
            ));
        }
    }

    fn fill_text_spans<'a>(&'a self, line_idx: usize, theme: &Theme, out: &mut Vec<ratatui::text::Span<'a>>) {
        let Some(&(span_start, span_end)) = self.text_line_span_ranges.get(line_idx) else { return; };
        if span_start > span_end || span_end > self.text_span_descriptors.len() {
            return;
        }
        for desc in &self.text_span_descriptors[span_start..span_end] {
            if desc.start <= desc.end && desc.end <= self.text_buffer.len() {
                let span_str = &self.text_buffer[desc.start..desc.end];
                out.push(ratatui::text::Span::styled(span_str, desc.token.to_style(theme)));
            }
        }
    }
}

use crate::config::layout_consts::PLAIN_TEXT_LINE_NUM_WIDTH;

impl ViewTransformer for PlainTextTransformer {
    fn clone_box(&self) -> Box<dyn ViewTransformer + 'static> {
        Box::new(PlainTextTransformer {
            panes: self.panes.clone(),
            visible_rows: 0,
            line_buffer: String::with_capacity(self.line_buffer.capacity()),
            text_buffer: String::with_capacity(self.text_buffer.capacity()),
            agent_buffer: String::with_capacity(self.agent_buffer.capacity()),
            text_span_descriptors: Vec::with_capacity(self.text_span_descriptors.capacity()),
            line_line_span_ranges: Vec::with_capacity(self.line_line_span_ranges.capacity()),
            text_line_span_ranges: Vec::with_capacity(self.text_line_span_ranges.capacity()),
            line_boundaries: Vec::with_capacity(self.line_boundaries.capacity()),
            text_boundaries: Vec::with_capacity(self.text_boundaries.capacity()),
            segments: Vec::with_capacity(self.segments.capacity()),
        })
    }

    fn id(&self) -> &str {
        TRANSFORMER_ID_PLAIN_TEXT
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.panes
    }

    fn calculate_cols(&self, total_char_width: usize) -> usize {
        let active_panes = self.panes.len();
        let border_overhead = 2 * active_panes;
        let section_dividers = active_panes.saturating_sub(1);
        let overhead = border_overhead + section_dividers;
        let usable_width = total_char_width.saturating_sub(overhead);
        usable_width.saturating_sub(PLAIN_TEXT_LINE_NUM_WIDTH)
    }

    fn pane_widths(&self, cols: usize) -> Vec<usize> {
        vec![PLAIN_TEXT_LINE_NUM_WIDTH, cols]
    }

    fn transform(
        &mut self,
        bytes: &[u8],
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        if cols == 0 {
            self.clear_all();
            return Ok(());
        }
        if bytes.is_empty() {
            self.clear_all();
            self.write_plain_text_baml_header(0, start_offset, cursor_offset, matches, active_match_idx);
            return Ok(());
        }

        self.clear_all();

        let _ = self.compute_segments_bounded(bytes, cols, None);
        let visible_rows = self.segments.len();
        self.visible_rows = visible_rows;

        self.reserve_plain_text_capacities(bytes.len(), cols, visible_rows);
        self.write_plain_text_baml_header(bytes.len(), start_offset, cursor_offset, matches, active_match_idx);

        self.process_plain_text_rows(bytes, cols, start_offset, cursor_offset, matches, active_match_idx);
        Ok(())
    }

    fn transform_bounded(
        &mut self,
        bytes: &[u8],
        cols: usize,
        max_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        self.transform_bounded_lines(
            bytes,
            cols,
            max_rows,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
        )
    }

    fn line_count(&self) -> usize {
        self.visible_rows
    }

    fn fill_pane_spans<'a>(
        &'a self,
        pane_idx: usize,
        line_idx: usize,
        theme: &Theme,
        out: &mut Vec<ratatui::text::Span<'a>>,
    ) {
        match pane_idx {
            0 => self.fill_line_num_spans(line_idx, theme, out),
            1 => self.fill_text_spans(line_idx, theme, out),
            _ => {}
        }
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        if pane_idx == 0 {
            let &(start, end) = self.line_line_span_ranges.get(line_idx)?;
            if start <= end && end <= self.line_buffer.len() {
                Some(&self.line_buffer[start..end])
            } else {
                None
            }
        } else if pane_idx == 1 {
            let &(start, end) = self.text_boundaries.get(line_idx)?;
            if start <= end && end <= self.text_buffer.len() {
                Some(&self.text_buffer[start..end])
            } else {
                None
            }
        } else {
            None
        }
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        &self.agent_buffer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use crate::buffered_file::{
        classify_byte, ByteCategory, GrepMatch, HexSymbolTransformer, PlainTextTransformer,
    };
    use crate::config::Theme;
    use ratatui::text::Span;

    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    #[test]
    fn test_view_transformer_trait_bounds_and_object_safety() {
        assert_send::<Box<dyn ViewTransformer>>();
        assert_sync::<Box<dyn ViewTransformer>>();
    }

    #[test]
    fn test_span_descriptor_derives() {
        let span1 = SpanDescriptor {
            token: SpanToken::Address,
            start: 0,
            end: 10,
        };
        let span2 = span1;
        assert_eq!(span1, span2);
        assert_eq!(format!("{:?}", span1), format!("{:?}", span2));
    }

    #[test]
    fn test_parity_empty_buffer_entry_guard() {
        let theme = Theme::default();
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // 1. Empty buffer with cols > 0 via ViewTransformer trait interface
        let _ = ViewTransformer::transform(&mut hex, &[], 16, 0, 0, &[], None);
        assert_eq!(hex.line_count(), 0);
        assert_eq!(hex.get_pane_line(0, 0), None);
        assert_eq!(hex.get_pane_line(1, 0), None);
        assert_eq!(hex.get_pane_line(2, 0), None);

        let mut scratch = Vec::with_capacity(32);
        hex.fill_pane_spans(0, 0, &theme, &mut scratch);
        assert!(scratch.is_empty());

        let _ = ViewTransformer::transform(&mut plain, &[], 16, 0, 0, &[], None);
        assert_eq!(plain.line_count(), 0);
        assert_eq!(plain.get_pane_line(0, 0), None);
        assert_eq!(plain.get_pane_line(1, 0), None);

        plain.fill_pane_spans(0, 0, &theme, &mut scratch);
        assert!(scratch.is_empty());

        // 2. Non-empty buffer with cols == 0 for HexSymbol entry guard
        let payload = b"hello world";
        let _ = ViewTransformer::transform(&mut hex, payload, 0, 0, 0, &[], None);
        assert_eq!(hex.line_count(), 0);
    }

    #[test]
    fn test_parity_standard_ascii_payload() {
        let payload = b"Standard ASCII payload line 1\nStandard ASCII payload line 2";
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // HexSymbol parity test
        let _ = ViewTransformer::transform(&mut hex, payload, 16, 0, 0, &[], None);
        assert!(hex.line_count() > 0);
        let expected_hex_lines = payload.len().div_ceil(16);
        assert_eq!(hex.line_count(), expected_hex_lines);

        for row in 0..hex.line_count() {
            let addr = hex.get_pane_line(0, row).expect("address line");
            let hex_str = hex.get_pane_line(1, row).expect("hex line");
            let sym_str = hex.get_pane_line(2, row).expect("symbol line");
            assert!(!addr.is_empty());
            assert!(!hex_str.is_empty());
            assert!(!sym_str.is_empty());
        }

        // PlainText parity test
        let _ = ViewTransformer::transform(&mut plain, payload, 20, 0, 0, &[], None);
        assert!(plain.line_count() > 0);
        for row in 0..plain.line_count() {
            let line_num = plain.get_pane_line(0, row).expect("line number");
            let content = plain.get_pane_line(1, row).expect("content line");
            assert!(!line_num.is_empty());
            assert!(!content.is_empty());
        }
    }

    #[test]
    fn test_parity_low_byte_control_pictures_and_null_priority() {
        let theme = Theme::default();
        let control_bytes: Vec<u8> = (0x00..=0x1F).collect();
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // 1. Check classification and style mapping priority for 0x00 vs 0x01..=0x1F
        assert_eq!(classify_byte(0x00), ByteCategory::Null);
        assert_eq!(theme.get_style(classify_byte(0x00)), theme.style_null);

        for b in 0x01..=0x1F {
            assert_eq!(classify_byte(b), ByteCategory::Control);
            assert_eq!(theme.get_style(classify_byte(b)), theme.style_control);
        }

        // 2. Transform through HexSymbolTransformer
        let _ = ViewTransformer::transform(&mut hex, &control_bytes, 16, 0, 0, &[], None);
        assert_eq!(hex.line_count(), 2);

        let sym_line0 = hex.get_pane_line(2, 0).unwrap();
        // First character must be control picture \u{2400} (␀)
        assert!(sym_line0.starts_with('\u{2400}'));

        // Verify exact special replacements in row 0: \t -> ⇥ (\u{21E5}), \n -> ␤ (\u{2424})
        assert_eq!(sym_line0, "␀␁␂␃␄␅␆␇␈\u{21E5}\u{2424}\u{240B}\u{240C}\u{240D}\u{240E}\u{240F}");

        let sym_line1 = hex.get_pane_line(2, 1).unwrap();
        let control_pics_16_to_31: String = (0x2410..=0x241F)
            .map(|code| std::char::from_u32(code).unwrap())
            .collect();
        assert_eq!(sym_line1, control_pics_16_to_31);

        // 3. Transform through PlainTextTransformer
        let _ = ViewTransformer::transform(&mut plain, &control_bytes, 16, 0, 0, &[], None);
        assert!(plain.line_count() >= 1);
    }

    #[test]
    fn test_parity_multibyte_utf8_sequences() {
        let payload = "Hello 🦀 Crab 🚀 Rocket 🎉 Party".as_bytes();
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // HexSymbol multi-byte UTF-8 handling
        let _ = ViewTransformer::transform(&mut hex, payload, 16, 0, 0, &[], None);
        assert_eq!(hex.line_count(), payload.len().div_ceil(16));

        for row in 0..hex.line_count() {
            let sym = hex.get_pane_line(2, row).unwrap();
            assert!(!sym.is_empty());
        }

        // PlainText multi-byte UTF-8 soft wrap handling
        let _ = ViewTransformer::transform(&mut plain, payload, 10, 0, 0, &[], None);
        assert!(plain.line_count() > 1);

        for row in 0..plain.line_count() {
            let content = plain.get_pane_line(1, row).unwrap();
            assert!(!content.is_empty());
        }
    }

    #[test]
    fn test_parity_full_binary_byte_range_coverage_0_to_255() {
        let full_range: Vec<u8> = (0..=255).collect();
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // Test across multiple column dimensions and odd byte boundaries
        for cols in [1, 7, 16, 17, 32, 33, 64] {
            // HexSymbolTransformer
            let _ = ViewTransformer::transform(&mut hex, &full_range, cols, 0, 0, &[], None);
            let expected_hex_lines = full_range.len().div_ceil(cols);
            assert_eq!(hex.line_count(), expected_hex_lines);

            for row in 0..hex.line_count() {
                assert!(hex.get_pane_line(0, row).is_some());
                assert!(hex.get_pane_line(1, row).is_some());
                assert!(hex.get_pane_line(2, row).is_some());
            }

            // PlainTextTransformer
            let _ = ViewTransformer::transform(&mut plain, &full_range, cols, 0, 0, &[], None);
            assert!(plain.line_count() > 0);
            for row in 0..plain.line_count() {
                assert!(plain.get_pane_line(0, row).is_some());
                assert!(plain.get_pane_line(1, row).is_some());
            }
        }
    }

    #[test]
    fn test_parity_zero_allocation_fill_pane_spans() {
        let theme = Theme::default();
        let full_range: Vec<u8> = (0..=255).collect();
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        let _ = ViewTransformer::transform(&mut hex, &full_range, 16, 0, 0, &[], None);
        let _ = ViewTransformer::transform(&mut plain, &full_range, 16, 0, 0, &[], None);

        // Pre-allocate scratchpad vector
        let mut scratch: Vec<Span> = Vec::with_capacity(128);
        let initial_capacity = scratch.capacity();

        // 1. Test HexSymbolTransformer fill_pane_spans zero reallocation
        for pane_idx in 0..hex.panes().len() {
            for line_idx in 0..hex.line_count() {
                hex.fill_pane_spans(pane_idx, line_idx, &theme, &mut scratch);
                assert_eq!(
                    scratch.capacity(),
                    initial_capacity,
                    "Heap reallocation occurred during HexSymbol fill_pane_spans(pane={}, line={})",
                    pane_idx,
                    line_idx
                );
                scratch.clear();
            }
        }

        // 2. Test PlainTextTransformer fill_pane_spans zero reallocation
        for pane_idx in 0..plain.panes().len() {
            for line_idx in 0..plain.line_count() {
                plain.fill_pane_spans(pane_idx, line_idx, &theme, &mut scratch);
                assert_eq!(
                    scratch.capacity(),
                    initial_capacity,
                    "Heap reallocation occurred during PlainText fill_pane_spans(pane={}, line={})",
                    pane_idx,
                    line_idx
                );
                scratch.clear();
            }
        }
    }

    #[test]
    fn test_parity_mcp_baml_toon_agent_representation_and_headers() {
        let payload = b"Hello\nWorld";
        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        // 1. HexSymbol BAML-TOON header & output parity
        let hex_panes = hex.panes();
        assert_eq!(hex_panes[0].header, "address");
        assert_eq!(hex_panes[1].header, "hex");
        assert_eq!(hex_panes[2].header, "symbol");

        let _ = ViewTransformer::transform(&mut hex, payload, 16, 0, 0, &[], None);
        let hex_toon = hex.get_agent_representation();
        assert!(hex_toon.starts_with("start_offset: "));
        let hex_decoded: serde_json::Value =
            toon_format::decode_default(hex_toon).expect("hex viewport must be valid TOON v4.4");
        let hex_rows = hex_decoded["rows"].as_array().unwrap();
        assert_eq!(hex_rows.len(), hex.line_count());
        for row in 0..hex.line_count() {
            let p0 = hex.get_pane_line(0, row).unwrap();
            let p1 = hex.get_pane_line(1, row).unwrap();
            let p2 = hex.get_pane_line(2, row).unwrap();
            assert_eq!(hex_rows[row]["address"].as_str().unwrap(), p0);
            assert_eq!(hex_rows[row]["hex"].as_str().unwrap(), p1);
            assert_eq!(hex_rows[row]["symbol"].as_str().unwrap(), p2);
        }

        // 2. PlainText TOON v4.4 header & output parity
        let plain_panes = plain.panes();
        assert_eq!(plain_panes[0].header, "line");
        assert_eq!(plain_panes[1].header, "content");

        let _ = ViewTransformer::transform(&mut plain, payload, 16, 0, 0, &[], None);
        let plain_toon = plain.get_agent_representation();
        assert!(plain_toon.starts_with("start_offset: "));
        let plain_decoded: serde_json::Value = toon_format::decode_default(plain_toon)
            .expect("plaintext viewport must be valid TOON v4.4");
        let plain_rows = plain_decoded["rows"].as_array().unwrap();
        assert_eq!(plain_rows.len(), plain.line_count());
        for row in 0..plain.line_count() {
            let p0 = plain.get_pane_line(0, row).unwrap();
            let p1 = plain.get_pane_line(1, row).unwrap();
            assert_eq!(plain_rows[row]["line"].as_str().unwrap(), p0);
            assert_eq!(plain_rows[row]["content"].as_str().unwrap(), p1);
        }
    }

    #[test]
    fn test_parity_search_highlights_and_cursor_styling() {
        let payload = b"Search target payload inside viewport";
        let matches = vec![GrepMatch {
            file_path: PathBuf::from("test.txt"),
            start: 7,
            end: 13,
            preview: "target".to_string(),
        }];

        let mut hex = HexSymbolTransformer::new();
        let mut plain = PlainTextTransformer::new();

        let _ = ViewTransformer::transform(&mut hex, payload, 16, 0, 7, &matches, Some(0));
        assert!(hex.line_count() > 0);
        let hex_toon = hex.get_agent_representation();
        assert!(!hex_toon.is_empty());

        let _ = ViewTransformer::transform(&mut plain, payload, 16, 0, 7, &matches, Some(0));
        assert!(plain.line_count() > 0);
        let plain_toon = plain.get_agent_representation();
        assert!(!plain_toon.is_empty());
    }
}
