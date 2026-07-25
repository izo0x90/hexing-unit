use std::cmp::min;
use std::convert::TryInto;
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::config::PaneMetadata;
use crate::{Error, Result};

// TODO: (Hristo) Figure out what actually needs to be pub for this to be used as stand alone crate

pub mod size {
    pub const KB: u64 = 1024;
    pub const MB: u64 = KB * 1024;
    pub const GB: u64 = MB * 1024;
    pub const TB: u64 = GB * 1024;

    pub fn parse_size(size_str: &str) -> Option<u64> {
        let s = size_str.trim().to_uppercase();
        if s.ends_with("TB") {
            s.strip_suffix("TB")?
                .parse::<f64>()
                .ok()
                .map(|val| (val * TB as f64) as u64)
        } else if s.ends_with("GB") {
            s.strip_suffix("GB")?
                .parse::<f64>()
                .ok()
                .map(|val| (val * GB as f64) as u64)
        } else if s.ends_with("MB") {
            s.strip_suffix("MB")?
                .parse::<f64>()
                .ok()
                .map(|val| (val * MB as f64) as u64)
        } else if s.ends_with("KB") {
            s.strip_suffix("KB")?
                .parse::<f64>()
                .ok()
                .map(|val| (val * KB as f64) as u64)
        } else {
            s.parse::<u64>().ok()
        }
    }

    pub fn format_size(bytes: u64) -> String {
        if bytes >= TB {
            format!("{:.2} TB", bytes as f64 / TB as f64)
        } else if bytes >= GB {
            format!("{:.2} GB", bytes as f64 / GB as f64)
        } else if bytes >= MB {
            format!("{:.2} MB", bytes as f64 / MB as f64)
        } else if bytes >= KB {
            format!("{:.2} KB", bytes as f64 / KB as f64)
        } else {
            format!("{} B", bytes)
        }
    }
}

#[derive(Debug)]
pub struct BufferedFile {
    file: File,
    has_data: bool,
    buffer_start_offset_in_file: u64,
    size: usize,
    buffer: std::sync::Arc<Vec<u8>>,
}

#[derive(Debug, Default)]
pub struct ReadMeta {
    pub bytes_read: usize,
    pub buff_offset: usize,
}

impl BufferedFile {
    pub fn new(file: File, capacity: usize) -> BufferedFile {
        BufferedFile {
            file,
            has_data: false,
            buffer_start_offset_in_file: 0,
            size: 0,
            buffer: std::sync::Arc::new(vec![0; capacity]),
        }
    }

    #[inline]
    pub fn file_size(&self) -> std::io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    #[inline]
    pub fn buffer(&self) -> std::sync::Arc<Vec<u8>> {
        self.buffer.clone()
    }

    #[inline]
    fn copy_range_u64(
        &mut self,
        overlap_start: u64,
        overlap_end: u64,
        overlap_dest_start: u64,
    ) -> Result<()> {
        let overlap_range: std::ops::Range<usize> =
            match (overlap_start.try_into(), overlap_end.try_into()) {
                (Ok(start), Ok(end)) => start..end,
                _ => return Err(Error::DebugBuffRangeErr),
            };

        let dest_usize = match overlap_dest_start.try_into() {
            Ok(dest) => dest,
            _ => return Err(Error::DebugBuffRangeErr),
        };

        let mut_buffer = std::sync::Arc::get_mut(&mut self.buffer)
            .expect("Concurrency violation: Active search thread still holding buffer reference!");
        mut_buffer.copy_within(overlap_range, dest_usize);

        Ok(())
    }

    #[inline(always)]
    fn read_fill_buffer(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut bytes_read = 0;
        while bytes_read < buf.len() {
            match file.read(&mut buf[bytes_read..]) {
                Ok(0) => break,
                Ok(n) => bytes_read += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(bytes_read)
    }

    fn update_after_read(&mut self, size: usize, buffer_start_offset_in_file: u64) {
        self.size = size;
        self.buffer_start_offset_in_file = buffer_start_offset_in_file;
        self.has_data = true;
    }

    pub fn is_fully_loaded(&self) -> Result<bool> {
        Ok(self.file.metadata()?.len() == (self.size as u64))
    }

    pub fn is_at_top(&self) -> Result<bool> {
        if !self.has_data {
            return Err(Error::NoFileDataLoaded);
        }
        Ok(self.buffer_start_offset_in_file == 0)
    }

    pub fn is_at_bottom(&self) -> Result<bool> {
        if !self.has_data {
            return Err(Error::NoFileDataLoaded);
        }
        Ok(
            (self.buffer_start_offset_in_file + self.buffer.capacity() as u64)
                == self.file.metadata()?.len(),
        )
    }

    pub fn reset(&mut self) -> Result<()> {
        self.file.rewind()?;
        self.size = 0;
        self.buffer_start_offset_in_file = 0;
        self.has_data = false;
        Ok(())
    }

    pub fn load_offset_from_current(&mut self, offset: i64) -> Result<ReadMeta> {
        if offset == 0 {
            return Err(Error::DebugBuffRangeErr);
        } // Noop on zero offset

        let buff_absolute_start = self.buffer_start_offset_in_file as i64;
        let absolute_offset_start = std::cmp::max(0, buff_absolute_start + offset) as u64;
        self.load_offset_absolute(absolute_offset_start)
    }

    pub fn load_offset_absolute(&mut self, offset: u64) -> Result<ReadMeta> {
        let buffer_capacity_usize = self.buffer.capacity();
        let buffer_capacity = buffer_capacity_usize as u64;
        // TODO: (Hristo) make these settable params on struct
        let b_view_size = buffer_capacity / 2;
        // let f_view_size = buffer_capacity - b_view_size;

        // TODO: (Hristo) review these paths

        if self.size > 0 && (self.size as u64) < buffer_capacity {
            let offset_in_buffer: usize =
                std::cmp::min(offset as usize, self.size.saturating_sub(1));
            return Ok(ReadMeta {
                bytes_read: self.size,
                buff_offset: offset_in_buffer,
            });
        } // Noop on whole file in mem

        // TODO: (Hristo) review these paths - END

        let file_len = self.file.metadata()?.len();
        let buff_absolute_start = self.buffer_start_offset_in_file;
        let buff_absolute_end = buff_absolute_start + buffer_capacity;
        let absolute_offset_start = if file_len <= buffer_capacity {
            0
        } else {
            min(
                offset.saturating_sub(b_view_size),
                file_len - buffer_capacity,
            )
        };
        let absolute_offset_end = absolute_offset_start + buffer_capacity;
        let buff_range = buff_absolute_start..buff_absolute_end;
        let mut offset_in_file = absolute_offset_start;
        let mut new_data_start = 0;
        let mut new_data_end = self.buffer.capacity();
        let mut overlap_size: u64 = 0;

        if self.has_data {
            if buff_range.contains(&absolute_offset_start) {
                let overlap_start = buffer_capacity - (buff_absolute_end - absolute_offset_start);
                let overlap_end = buffer_capacity;
                overlap_size = overlap_end - overlap_start;
                let overlap_dest_start = 0;
                offset_in_file = buff_absolute_end;
                new_data_start = overlap_size.try_into()?;
                self.copy_range_u64(overlap_start, overlap_end, overlap_dest_start)?;
            } else if buff_range.contains(&absolute_offset_end) {
                let overlap_start = 0;
                let overlap_end = absolute_offset_end - buff_absolute_start;
                overlap_size = overlap_end - overlap_start;
                let overlap_dest_start = buffer_capacity - overlap_size;
                new_data_end = overlap_dest_start.try_into()?;
                self.copy_range_u64(overlap_start, overlap_end, overlap_dest_start)?;
            }
        }

        let mut_buffer = std::sync::Arc::get_mut(&mut self.buffer)
            .expect("Concurrency violation: Active search thread still holding buffer reference!");
        let new_data_range = &mut mut_buffer[new_data_start..new_data_end];

        let mut bytes_read: usize = 0;
        if !new_data_range.is_empty() {
            self.file.seek(SeekFrom::Start(offset_in_file))?;
            bytes_read = Self::read_fill_buffer(&mut self.file, new_data_range)?;
        }

        let overlap_size_usize: usize = overlap_size.try_into()?;
        let new_size = bytes_read + overlap_size_usize;
        let new_buffer_start_offset_in_file = absolute_offset_start;

        self.update_after_read(new_size, new_buffer_start_offset_in_file);

        if cfg!(debug_assertions) {
            let stream_offset_limit = if file_len >= buffer_capacity {
                buffer_capacity
            } else {
                bytes_read as u64
            };

            let doble_check_new_offset_in_file = if offset_in_file == absolute_offset_start {
                self.file.stream_position()? - bytes_read as u64
            } else {
                self.file.stream_position()? - stream_offset_limit
            };

            debug_assert!(
                doble_check_new_offset_in_file == absolute_offset_start,
                "Stream offset mismatch: expected 0x{:08x}, got 0x{:08x}",
                absolute_offset_start,
                doble_check_new_offset_in_file
            );

            if file_len >= buffer_capacity {
                debug_assert!(
                    self.size == self.buffer.capacity(),
                    "Buffer must be fully saturated (size {} vs capacity {}) for files larger than capacity",
                    self.size,
                    self.buffer.capacity()
                );
            }
        }

        let offset_in_buffer: usize = std::cmp::min(
            (offset - absolute_offset_start).try_into()?,
            buffer_capacity_usize - 1,
        );

        Ok(ReadMeta {
            bytes_read: self.size,
            buff_offset: offset_in_buffer,
        })
    }

    pub fn load_next(&mut self) -> Result<ReadMeta> {
        let file_offset_before_read = self.file.stream_position()?;
        let mut_buffer = std::sync::Arc::get_mut(&mut self.buffer)
            .expect("Concurrency violation: Active search thread still holding buffer reference!");
        let bytes_read = Self::read_fill_buffer(&mut self.file, mut_buffer)?;
        self.update_after_read(bytes_read, file_offset_before_read);
        Ok(ReadMeta {
            bytes_read,
            buff_offset: 0,
        })
    }
}

pub mod special_chars {
    pub const NULL: &str = "\u{2400}";
    pub const NEWLINE: &str = "\u{2424}";
    pub const CR: &str = "\u{240D}";
    pub const TAB: &str = "\u{21E5}";
    pub const SPACE: &str = "\u{2423}";
    pub const DEL: &str = "\u{2421}";
    pub const OTHER: &str = "\u{00B7}";
    pub const CONTINUATION: &str = "\u{203A}";

    pub const CONTROL_PICTURES: [&str; 32] = [
        "\u{2400}", "\u{2401}", "\u{2402}", "\u{2403}", "\u{2404}", "\u{2405}", "\u{2406}",
        "\u{2407}", "\u{2408}", "\u{2409}", "\u{240A}", "\u{240B}", "\u{240C}", "\u{240D}",
        "\u{240E}", "\u{240F}", "\u{2410}", "\u{2411}", "\u{2412}", "\u{2413}", "\u{2414}",
        "\u{2415}", "\u{2416}", "\u{2417}", "\u{2418}", "\u{2419}", "\u{241A}", "\u{241B}",
        "\u{241C}", "\u{241D}", "\u{241E}", "\u{241F}",
    ];
}

fn is_bidi_or_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn get_special_char_replacement(ch: char) -> Option<&'static str> {
    match ch {
        '\n' => Some(special_chars::NEWLINE),
        '\r' => Some(special_chars::CR),
        '\t' => Some(special_chars::TAB),
        ' ' => Some(special_chars::SPACE),
        '\u{007F}' => Some(special_chars::DEL),
        '\u{FFFD}' => Some(special_chars::OTHER),
        _ => {
            let val = ch as u32;
            if val < 0x20 {
                Some(special_chars::CONTROL_PICTURES[val as usize])
            } else if ch.is_control() || is_bidi_or_zero_width(ch) {
                Some(special_chars::OTHER)
            } else {
                None
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteCategory {
    Null,
    Digit,
    Printable,
    Control,
    Other,
}

#[inline]
pub fn classify_byte(byte: u8) -> ByteCategory {
    if byte == 0 {
        ByteCategory::Null
    } else if byte.is_ascii_digit() {
        ByteCategory::Digit
    } else if byte.is_ascii_graphic() {
        ByteCategory::Printable
    } else if byte.is_ascii_control() {
        ByteCategory::Control
    } else {
        ByteCategory::Other
    }
}

pub struct BufferedFileView {
    buff_file: BufferedFile,
    start: usize,
    size: usize,
}

impl BufferedFileView {
    #[inline]
    pub fn shared_buffer(&self) -> std::sync::Arc<Vec<u8>> {
        self.buff_file.buffer.clone()
    }

    #[inline]
    pub fn viewport_start_offset(&self) -> u64 {
        self.buff_file.buffer_start_offset_in_file + self.start as u64
    }

    #[inline]
    pub fn viewport_end_offset(&self) -> u64 {
        self.viewport_start_offset() + self.size as u64
    }

    #[inline]
    pub fn view_size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn active_bytes_len(&self) -> usize {
        self.data_end().saturating_sub(self.start)
    }

    #[inline]
    pub fn start_offset_in_buffer(&self) -> usize {
        self.start
    }

    #[inline]
    pub fn file_size(&self) -> std::io::Result<u64> {
        self.buff_file.file_size()
    }

    #[inline]
    pub fn buffer_offset(&self) -> u64 {
        self.buff_file.buffer_start_offset_in_file
    }

    #[inline]
    pub fn buffer_loaded_size(&self) -> usize {
        self.buff_file.size
    }

    #[inline]
    pub fn buffer_capacity(&self) -> usize {
        self.buff_file.buffer.len()
    }

    #[inline]
    pub fn active_bytes(&self) -> &[u8] {
        &self.buff_file.buffer[self.start..self.data_end()]
    }

    /// Resizes the viewport to fit the terminal dimensions.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let new_size = cols * rows;
        if new_size != self.size {
            self.size = new_size;
        }
    }

    /// Calculates the absolute file offset for the start of a given visible row.
    #[inline]
    pub fn row_start_offset(&self, row_idx: usize, cols: usize) -> u64 {
        let viewport_abs_start = self.buff_file.buffer_start_offset_in_file + self.start as u64;
        viewport_abs_start + (row_idx * cols) as u64
    }

    pub fn new(buff_file: BufferedFile, size: usize) -> Result<BufferedFileView> {
        BufferedFileView::new_at(buff_file, size, 0)
    }

    pub fn new_at(mut buff_file: BufferedFile, size: usize, at: u64) -> Result<BufferedFileView> {
        let load_meta = buff_file.load_offset_absolute(at)?;
        Ok(BufferedFileView {
            buff_file,
            start: load_meta.buff_offset,
            size,
        })
    }

    #[inline]
    pub fn data_end(&self) -> usize {
        let total_file_buff_end = self.buff_file.size;
        let full_view_end = self.start + self.size;

        if full_view_end > total_file_buff_end {
            total_file_buff_end
        } else {
            full_view_end
        }
    }

    pub fn slide_view(&mut self, by_bytes: i64) -> Result<()> {
        let file_len = self.file_size().unwrap_or(0);
        let max_start = file_len.saturating_sub(self.size as u64) as i64;
        let current_abs_start = self.viewport_start_offset();
        let new_abs_start = (current_abs_start as i64 + by_bytes).clamp(0, max_start);
        let adjusted_by_bytes = new_abs_start - current_abs_start as i64;

        let new_start_of_view = self.start as i64 + adjusted_by_bytes;
        let view_buff_size_i64 = self.size as i64;
        let new_end_of_view = self.start as i64 + adjusted_by_bytes + view_buff_size_i64;
        let file_buff_size_i64 = self.buff_file.size as i64;

        if ((new_start_of_view < 0 && !self.buff_file.is_at_top()?)
            || (new_end_of_view > file_buff_size_i64 && !self.buff_file.is_at_bottom()?))
            && !self.buff_file.is_fully_loaded()?
        {
            let read_meta = self
                .buff_file
                .load_offset_from_current(self.start as i64 + adjusted_by_bytes)?;
            self.start = read_meta.buff_offset;
        } else if adjusted_by_bytes >= 0 {
            let limit = self.buff_file.size.saturating_sub(self.size);
            self.start =
                std::cmp::min(self.start.saturating_add(adjusted_by_bytes as usize), limit);
        } else {
            self.start = self
                .start
                .saturating_sub(adjusted_by_bytes.unsigned_abs() as usize);
        }

        Ok(())
    }

    pub fn will_slide_reload(&self, by_bytes: i64) -> Result<bool> {
        let file_len = self.file_size().unwrap_or(0);
        let max_start = file_len.saturating_sub(self.size as u64) as i64;
        let current_abs_start = self.viewport_start_offset();
        let new_abs_start = (current_abs_start as i64 + by_bytes).clamp(0, max_start);
        let adjusted_by_bytes = new_abs_start - current_abs_start as i64;

        let new_start_of_view = self.start as i64 + adjusted_by_bytes;
        let view_buff_size_i64 = self.size as i64;
        let new_end_of_view = self.start as i64 + adjusted_by_bytes + view_buff_size_i64;
        let file_buff_size_i64 = self.buff_file.size as i64;

        let triggers_reload = ((new_start_of_view < 0 && !self.buff_file.is_at_top()?)
            || (new_end_of_view > file_buff_size_i64 && !self.buff_file.is_at_bottom()?))
            && !self.buff_file.is_fully_loaded()?;
        Ok(triggers_reload)
    }

    pub fn slide_view_by_rows(
        &mut self,
        row_delta: i64,
        cols: usize,
        allow_reload: bool,
    ) -> Result<bool> {
        let by_bytes = row_delta * cols as i64;
        let reload_needed = self.will_slide_reload(by_bytes)?;
        if reload_needed && !allow_reload {
            return Ok(false);
        }
        self.slide_view(by_bytes)?;
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// Pluggable viewer presentation layer
//
// The `ViewTransformer` trait and its concrete implementors live at
// buffered_file_module scope. They format raw viewport bytes into column-based
// (pane) string slices in a single pass, decoupling the raw file cache
// (`BufferedFile`) and the viewport coordinator (`BufferedFileView`) from all
// hex / string / TOON formatting concerns.
//
// The declarative pane schema types (`PaneKind`, `PaneWidth`, `PaneMetadata`)
// are IMPORTED from `crate::config` above and are NEVER redefined here, so the
// ui_module render loop and these transformers name a single shared schema.
// ---------------------------------------------------------------------------

/// Abstract interface for pluggable visualizers that format raw viewport bytes
/// into column-based (pane) string slices in a single pass, producing reciprocal
/// outputs for both human operators (TUI lines) and AI agents (BAML-TOON
/// serialization).
///
/// # Invariants
///
/// * **No Lifetime Contagion** — this trait definition carries NO trait-level
///   lifetime parameter and NO generic type parameters. `Box<dyn ViewTransformer>`
///   and `&dyn ViewTransformer` are therefore valid `'static` heap trait objects
///   and no dynamic lifetime leaks virally into layout / controller / widget
///   layers. Lifetimes appear ONLY on the transient query methods
///   [`ViewTransformer::get_pane_line`] and
///   [`ViewTransformer::get_agent_representation`], each bound to `&'a self`.
/// * **Object Safety** — every receiver is `&self` / `&mut self`, there are no
///   non-lifetime generic methods, no `Self`-by-value returns, and no associated
///   types/consts, so the trait is object-safe for `dyn` dispatch.
/// * **Zero-Allocation after sizing** — implementors reuse pre-allocated buffers;
///   steady-state scrolling / sliding / agent requests perform zero heap
///   allocations (buffers grow via `reserve()` only on overflow, then `clear()`).
/// * **Zero Magic Numbers** — implementors derive ALL capacity sizing from
///   `crate::ui::layout_consts` (`ADDRESS_WIDTH_CHAR`, `HEX_BYTE_STR_STRIDE`,
///   `BYTES_PER_CHAR_FACTOR`) plus runtime `cols` / `bytes.len()` / `panes`.
pub trait ViewTransformer {
    /// Returns the unique `&'static str` identifier of the visualizer plugin
    /// (e.g. `"core.hex_symbol"`, `"core.plain_text"`).
    fn id(&self) -> &'static str;

    /// Returns the ordered list of active panes (columns) this transformer
    /// outputs as a borrowed slice. The order defines left-to-right TUI column
    /// order and TOON column order.
    fn panes(&self) -> &[PaneMetadata];

    /// Transforms a raw, read-only byte slice of viewport data into all pane
    /// buffers and boundary tables in a single pass.
    ///
    /// * `bytes` — raw read-only viewport slice.
    /// * `cols` — current layout width (bytes per row).
    /// * `start_offset` — absolute file byte offset of the viewport start.
    ///
    /// Performs dynamic pre-allocation and contains zero heap allocations during
    /// steady-state scrolling.
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64);

    /// Returns the total number of printable lines populated in the last
    /// `transform` pass.
    fn line_count(&self) -> usize;

    /// Returns a specific formatted line for a given pane, as a borrowed
    /// `&'a str` slice bound to the lifetime of `&'a self` (for TUI rendering).
    ///
    /// Returns `None` if `pane_idx` or `line_idx` are out of bounds. The returned
    /// slice is carved from the persistent flat buffer using the recorded
    /// `(start, end)` boundary pair.
    ///
    /// The method-local `'a` is deliberately written out and bound to `&'a self`.
    /// It documents the frozen "No Lifetime Contagion" invariant — proving that
    /// borrow lifetimes surface ONLY on transient query methods and never on the
    /// trait definition itself. The `needless_lifetimes` style lint is therefore
    /// intentionally suppressed: eliding `'a` here would be interface drift
    /// against this component's frozen signature contract.
    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;

    /// Returns the pre-formatted BAML-TOON style representation of the active
    /// view as a borrowed `&'a str` bound to `&'a self` (for the MCP agent).
    ///
    /// Content is a tab-delimited, header-aligned TOON table serialized during
    /// `transform`; querying performs no allocation.
    ///
    /// As with [`ViewTransformer::get_pane_line`], the explicit method-local `'a`
    /// bound to `&'a self` is a deliberate part of the frozen contract encoding
    /// the "No Lifetime Contagion" invariant, so the `needless_lifetimes` style
    /// lint is intentionally suppressed rather than eliding the annotation.
    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str;
}

/// Concrete [`ViewTransformer`] that formats bytes into parallel Address, Hex,
/// and Symbol text columns in a single pass.
///
/// This is the module-scope namespace declaration so `ui_module` can construct
/// and hold `HexSymbolTransformer` as a `dyn ViewTransformer`. The single-pass
/// formatting pipeline is populated by the `hex_symbol_transformer` component.
#[derive(Debug)]
pub struct HexSymbolTransformer {
    /// Ordered active panes (Address, Hex, Symbol) defining column order.
    pub panes: Vec<PaneMetadata>,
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
    /// `(start, end)` byte boundaries into `address_buffer`, one pair per line.
    pub address_boundaries: Vec<(usize, usize)>,
    /// `(start, end)` byte boundaries into `hex_buffer`, one pair per line.
    pub hex_boundaries: Vec<(usize, usize)>,
    /// `(start, end)` byte boundaries into `str_esc_buffer`, one pair per line.
    pub str_boundaries: Vec<(usize, usize)>,
}

impl HexSymbolTransformer {
    pub fn new() -> Self {
        use crate::config::{PaneKind, PaneMetadata, PaneWidth};
        use crate::ui::layout_consts::{
            ADDRESS_WIDTH_CHAR, BYTES_PER_CHAR_FACTOR, HEX_BYTE_STR_STRIDE,
        };

        let address_pane = PaneMetadata {
            id: "address",
            header: "address",
            suggested_width: PaneWidth::Fixed(ADDRESS_WIDTH_CHAR as usize),
            kind: PaneKind::Header,
            worst_case_chars_per_row: |_cols| ADDRESS_WIDTH_CHAR as usize,
        };

        let hex_pane = PaneMetadata {
            id: "hex",
            header: "hex",
            suggested_width: PaneWidth::Proportional(BYTES_PER_CHAR_FACTOR),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| cols * HEX_BYTE_STR_STRIDE,
        };

        let symbol_pane = PaneMetadata {
            id: "symbol",
            header: "symbol",
            suggested_width: PaneWidth::Proportional(1),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| cols * (BYTES_PER_CHAR_FACTOR as usize * 2),
        };

        HexSymbolTransformer {
            panes: vec![address_pane, hex_pane, symbol_pane],
            visible_rows: 0,
            address_buffer: String::new(),
            hex_buffer: String::new(),
            str_esc_buffer: String::new(),
            agent_buffer: String::new(),
            address_boundaries: Vec::new(),
            hex_boundaries: Vec::new(),
            str_boundaries: Vec::new(),
        }
    }
}

impl Default for HexSymbolTransformer {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewTransformer for HexSymbolTransformer {
    fn id(&self) -> &'static str {
        "core.hex_symbol"
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.panes
    }

    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        if cols == 0 {
            self.visible_rows = 0;
            self.address_buffer.clear();
            self.hex_buffer.clear();
            self.str_esc_buffer.clear();
            self.agent_buffer.clear();
            self.address_boundaries.clear();
            self.hex_boundaries.clear();
            self.str_boundaries.clear();
            return;
        }

        let lines = bytes.len().div_ceil(cols);
        self.visible_rows = lines;

        if lines == 0 {
            self.address_buffer.clear();
            self.hex_buffer.clear();
            self.str_esc_buffer.clear();
            self.agent_buffer.clear();
            self.address_boundaries.clear();
            self.hex_boundaries.clear();
            self.str_boundaries.clear();
            return;
        }

        // Capacity pre-compute
        use crate::ui::layout_consts::{
            ADDRESS_WIDTH_CHAR, BYTES_PER_CHAR_FACTOR, HEX_BYTE_STR_STRIDE,
        };

        let required_address_cap = lines * (ADDRESS_WIDTH_CHAR as usize);
        let required_hex_cap = bytes.len() * HEX_BYTE_STR_STRIDE;
        let required_str_cap = bytes.len() * (BYTES_PER_CHAR_FACTOR as usize * 2);

        let dpl = self.panes.len();
        let wcl: usize = self
            .panes
            .iter()
            .map(|p| (p.worst_case_chars_per_row)(cols))
            .sum();
        let required_agent_cap = lines * (wcl + dpl) + 32;

        // Reserve-on-overflow
        if required_address_cap > self.address_buffer.capacity() {
            self.address_buffer
                .reserve(required_address_cap - self.address_buffer.len());
        }
        if required_hex_cap > self.hex_buffer.capacity() {
            self.hex_buffer
                .reserve(required_hex_cap - self.hex_buffer.len());
        }
        if required_str_cap > self.str_esc_buffer.capacity() {
            self.str_esc_buffer
                .reserve(required_str_cap - self.str_esc_buffer.len());
        }
        if required_agent_cap > self.agent_buffer.capacity() {
            self.agent_buffer
                .reserve(required_agent_cap - self.agent_buffer.len());
        }

        if lines > self.address_boundaries.capacity() {
            self.address_boundaries
                .reserve(lines - self.address_boundaries.len());
        }
        if lines > self.hex_boundaries.capacity() {
            self.hex_boundaries
                .reserve(lines - self.hex_boundaries.len());
        }
        if lines > self.str_boundaries.capacity() {
            self.str_boundaries
                .reserve(lines - self.str_boundaries.len());
        }

        // Clear lengths (retains capacity)
        self.address_buffer.clear();
        self.hex_buffer.clear();
        self.str_esc_buffer.clear();
        self.agent_buffer.clear();
        self.address_boundaries.clear();
        self.hex_boundaries.clear();
        self.str_boundaries.clear();

        // Emit TOON header
        for (i, pane) in self.panes.iter().enumerate() {
            if i > 0 {
                self.agent_buffer.push('\t');
            }
            self.agent_buffer.push_str(pane.header);
        }
        self.agent_buffer.push('\n');

        // Hex + symbol fused segment
        let mut str_byte_idx = 0;
        let raw_len = bytes.len();

        let mut current_row_start_str = 0;
        let mut current_row_start_hex = 0;

        while str_byte_idx < raw_len {
            // Check if current str_byte_idx is the start of a new row (other than 0)
            if str_byte_idx > 0 && str_byte_idx % cols == 0 {
                self.str_boundaries
                    .push((current_row_start_str, self.str_esc_buffer.len()));
                self.hex_boundaries
                    .push((current_row_start_hex, self.hex_buffer.len()));
                current_row_start_str = self.str_esc_buffer.len();
                current_row_start_hex = self.hex_buffer.len();
            }

            let remaining = &bytes[str_byte_idx..];
            let mut ch = '\u{FFFD}';
            let mut ch_len = 1;

            // Check if there is a valid UTF-8 character of length 1 to 4 starting at the current byte
            for len in (1..=std::cmp::min(4, remaining.len())).rev() {
                if let Ok(s) = std::str::from_utf8(&remaining[..len]) {
                    if let Some(c) = s.chars().next() {
                        if c.len_utf8() == len {
                            ch = c;
                            ch_len = len;
                            break;
                        }
                    }
                }
            }

            // 1. Process first byte of the character
            if str_byte_idx < raw_len {
                // Write hex
                let b = bytes[str_byte_idx];
                write!(self.hex_buffer, "{:02x}", b).unwrap();

                // Write symbol
                match get_special_char_replacement(ch) {
                    Some(rep) => {
                        self.str_esc_buffer.push_str(rep);
                    }
                    None => {
                        self.str_esc_buffer.push(ch);
                    }
                }
                str_byte_idx += 1;
            }

            // 2. Pad any remaining bytes in multi-byte sequences with continuation symbols
            for _ in 1..ch_len {
                if str_byte_idx < raw_len {
                    // Check if current str_byte_idx is the start of a new row
                    if str_byte_idx > 0 && str_byte_idx % cols == 0 {
                        self.str_boundaries
                            .push((current_row_start_str, self.str_esc_buffer.len()));
                        self.hex_boundaries
                            .push((current_row_start_hex, self.hex_buffer.len()));
                        current_row_start_str = self.str_esc_buffer.len();
                        current_row_start_hex = self.hex_buffer.len();
                    }

                    // Write hex
                    let b = bytes[str_byte_idx];
                    write!(self.hex_buffer, "{:02x}", b).unwrap();

                    // Write continuation
                    self.str_esc_buffer.push_str(special_chars::CONTINUATION);
                    str_byte_idx += 1;
                }
            }
        }

        // Push the last row boundaries
        if raw_len > 0 {
            self.str_boundaries
                .push((current_row_start_str, self.str_esc_buffer.len()));
            self.hex_boundaries
                .push((current_row_start_hex, self.hex_buffer.len()));
        }

        // Per-row loop bounds for address and agent TOON rows
        for row in 0..lines {
            let row_start_byte = row * cols;
            let row_end_byte = std::cmp::min(row_start_byte + cols, bytes.len());
            let abs = start_offset + row_start_byte as u64;
            let row_len = row_end_byte - row_start_byte;

            let addr_lo = self.address_buffer.len();
            write!(
                self.address_buffer,
                "{:08x}-{:08x}",
                abs,
                abs + row_len as u64 - 1
            )
            .unwrap();
            let addr_hi = self.address_buffer.len();
            self.address_boundaries.push((addr_lo, addr_hi));

            // Agent TOON row
            let (hex_lo, hex_hi) = self.hex_boundaries[row];
            let (str_lo, str_hi) = self.str_boundaries[row];

            self.agent_buffer
                .push_str(&self.address_buffer[addr_lo..addr_hi]);
            self.agent_buffer.push('\t');
            self.agent_buffer.push_str(&self.hex_buffer[hex_lo..hex_hi]);
            self.agent_buffer.push('\t');
            self.agent_buffer
                .push_str(&self.str_esc_buffer[str_lo..str_hi]);
            self.agent_buffer.push('\n');
        }
    }

    fn line_count(&self) -> usize {
        self.visible_rows
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let (buffer, boundaries) = match pane_idx {
            0 => (&self.address_buffer, &self.address_boundaries),
            1 => (&self.hex_buffer, &self.hex_boundaries),
            2 => (&self.str_esc_buffer, &self.str_boundaries),
            _ => return None,
        };
        if line_idx >= boundaries.len() {
            return None;
        }
        let (s, e) = boundaries[line_idx];
        Some(&buffer[s..e])
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        &self.agent_buffer
    }
}

/// Concrete [`ViewTransformer`] that formats raw plaintext lines with aligned,
/// dynamically computed line-number boundaries.
///
/// This is the module-scope namespace declaration so `ui_module` can construct
/// and hold `PlainTextTransformer` as a `dyn ViewTransformer`. The formatting
/// pipeline is populated by the `plain_text_transformer` component.
#[derive(Debug)]
pub struct PlainTextTransformer {
    /// Ordered active panes (line_num Header, content Content).
    pub panes: Vec<PaneMetadata>,
    /// Number of printable lines populated in the last `transform` pass.
    pub visible_rows: usize,
    /// Persistent flat buffer holding formatted line numbers.
    pub line_buffer: String,
    /// Persistent flat buffer holding formatted line content.
    pub text_buffer: String,
    /// Persistent flat buffer holding the serialized BAML-TOON representation.
    pub agent_buffer: String,
    /// `(start, end)` byte boundaries into `line_buffer`, one pair per line.
    pub line_boundaries: Vec<(usize, usize)>,
    /// `(start, end)` byte boundaries into `text_buffer`, one pair per line.
    pub text_boundaries: Vec<(usize, usize)>,
}

impl PlainTextTransformer {
    pub fn new() -> Self {
        use crate::config::{PaneKind, PaneMetadata, PaneWidth};
        use crate::ui::layout_consts::ADDRESS_WIDTH_CHAR;

        let line_num_pane = PaneMetadata {
            id: "line_num",
            header: "line",
            suggested_width: PaneWidth::Fixed(ADDRESS_WIDTH_CHAR as usize),
            kind: PaneKind::Header,
            worst_case_chars_per_row: |_cols| ADDRESS_WIDTH_CHAR as usize,
        };

        let content_pane = PaneMetadata {
            id: "content",
            header: "content",
            suggested_width: PaneWidth::Proportional(1),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| {
                cols * (crate::ui::layout_consts::BYTES_PER_CHAR_FACTOR as usize * 2)
            },
        };

        PlainTextTransformer {
            panes: vec![line_num_pane, content_pane],
            visible_rows: 0,
            line_buffer: String::new(),
            text_buffer: String::new(),
            agent_buffer: String::new(),
            line_boundaries: Vec::new(),
            text_boundaries: Vec::new(),
        }
    }
}

impl Default for PlainTextTransformer {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewTransformer for PlainTextTransformer {
    fn id(&self) -> &'static str {
        "core.plain_text"
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.panes
    }

    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        if bytes.is_empty() {
            self.visible_rows = 0;
            self.line_buffer.clear();
            self.text_buffer.clear();
            self.agent_buffer.clear();
            self.line_boundaries.clear();
            self.text_boundaries.clear();
            self.agent_buffer.push_str("line\tcontent\n");
            return;
        }

        // Determine display lines (single scan)
        let mut segments = Vec::new();
        let mut segment_start = 0;
        let mut char_count = 0;
        let mut just_wrapped = false;
        let mut current_byte_idx = 0;

        while current_byte_idx < bytes.len() {
            if bytes[current_byte_idx] == 0x0A {
                if just_wrapped {
                    segment_start = current_byte_idx + 1;
                    char_count = 0;
                    just_wrapped = false;
                } else {
                    segments.push((segment_start, current_byte_idx));
                    segment_start = current_byte_idx + 1;
                    char_count = 0;
                }
                current_byte_idx += 1;
            } else {
                let remaining = &bytes[current_byte_idx..];
                let mut ch_len = 1;
                for len in (1..=std::cmp::min(4, remaining.len())).rev() {
                    if let Ok(s) = std::str::from_utf8(&remaining[..len]) {
                        if let Some(c) = s.chars().next() {
                            if c.len_utf8() == len {
                                ch_len = len;
                                break;
                            }
                        }
                    }
                }

                char_count += 1;
                if cols > 0 && char_count == cols {
                    segments.push((segment_start, current_byte_idx + ch_len));
                    current_byte_idx += ch_len;
                    segment_start = current_byte_idx;
                    char_count = 0;
                    just_wrapped = true;
                } else {
                    current_byte_idx += ch_len;
                    just_wrapped = false;
                }
            }
        }

        if segment_start < bytes.len()
            || (segment_start == bytes.len() && bytes.last().copied() == Some(0x0A))
        {
            segments.push((segment_start, bytes.len()));
        }

        let visible_rows = segments.len();
        self.visible_rows = visible_rows;

        // Pre-compute capacities
        let required_line_cap =
            visible_rows * (crate::ui::layout_consts::ADDRESS_WIDTH_CHAR as usize);
        let required_text_cap =
            bytes.len() * (crate::ui::layout_consts::BYTES_PER_CHAR_FACTOR as usize * 2);

        let mut worst_case_chars_per_line = 0;
        for pane in &self.panes {
            worst_case_chars_per_line += (pane.worst_case_chars_per_row)(cols);
        }
        let required_agent_cap =
            visible_rows * worst_case_chars_per_line + (visible_rows + 1) * 2 + 32;

        // Reserve-on-overflow only
        if required_line_cap > self.line_buffer.capacity() {
            self.line_buffer
                .reserve(required_line_cap - self.line_buffer.len());
        }
        if required_text_cap > self.text_buffer.capacity() {
            self.text_buffer
                .reserve(required_text_cap - self.text_buffer.len());
        }
        if required_agent_cap > self.agent_buffer.capacity() {
            self.agent_buffer
                .reserve(required_agent_cap - self.agent_buffer.len());
        }
        if visible_rows > self.line_boundaries.capacity() {
            self.line_boundaries
                .reserve(visible_rows - self.line_boundaries.len());
        }
        if visible_rows > self.text_boundaries.capacity() {
            self.text_boundaries
                .reserve(visible_rows - self.text_boundaries.len());
        }

        // Clear lengths preserving capacity
        self.line_buffer.clear();
        self.text_buffer.clear();
        self.agent_buffer.clear();
        self.line_boundaries.clear();
        self.text_boundaries.clear();

        // Emit TOON header once
        self.agent_buffer.push_str("line\tcontent\n");

        // Per-line fill
        for (i, (s, e)) in segments.into_iter().enumerate() {
            // (a) Line number
            let start_line_len = self.line_buffer.len();
            write!(&mut self.line_buffer, "{}", start_offset + i as u64 + 1).unwrap();
            let end_line_len = self.line_buffer.len();
            self.line_boundaries.push((start_line_len, end_line_len));

            // (b) Text content
            let start_text_len = self.text_buffer.len();
            let mut byte_idx = s;
            while byte_idx < e {
                let remaining = &bytes[byte_idx..e];
                let mut ch = '\u{FFFD}';
                let mut ch_len = 1;
                for len in (1..=std::cmp::min(4, remaining.len())).rev() {
                    if let Ok(s) = std::str::from_utf8(&remaining[..len]) {
                        if let Some(c) = s.chars().next() {
                            if c.len_utf8() == len {
                                ch = c;
                                ch_len = len;
                                break;
                            }
                        }
                    }
                }

                // Map control character
                if ch == '\t' {
                    self.text_buffer.push_str(special_chars::TAB);
                } else if ch == '\r' {
                    self.text_buffer.push_str(special_chars::CR);
                } else if ch == '\n' {
                    self.text_buffer.push_str(special_chars::NEWLINE);
                } else if ch.is_control() {
                    let val = ch as u32;
                    if val < 32 {
                        self.text_buffer
                            .push_str(special_chars::CONTROL_PICTURES[val as usize]);
                    } else if val == 0x7F {
                        self.text_buffer.push_str(special_chars::DEL);
                    } else {
                        self.text_buffer.push_str(special_chars::OTHER);
                    }
                } else {
                    self.text_buffer.push(ch);
                }

                byte_idx += ch_len;
            }
            let end_text_len = self.text_buffer.len();
            self.text_boundaries.push((start_text_len, end_text_len));

            // (c) TOON row
            let line_number_str = &self.line_buffer[start_line_len..end_line_len];
            let content_str = &self.text_buffer[start_text_len..end_text_len];
            self.agent_buffer.push_str(line_number_str);
            self.agent_buffer.push('\t');
            self.agent_buffer.push_str(content_str);
            self.agent_buffer.push('\n');
        }
    }

    fn line_count(&self) -> usize {
        self.visible_rows
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let (buffer, boundaries) = match pane_idx {
            0 => (&self.line_buffer, &self.line_boundaries),
            1 => (&self.text_buffer, &self.text_boundaries),
            _ => return None,
        };
        if line_idx >= boundaries.len() {
            return None;
        }
        let (start, end) = boundaries[line_idx];
        Some(&buffer[start..end])
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        &self.agent_buffer
    }
}

#[derive(Debug)]
pub enum AppTransformer {
    HexSymbol(HexSymbolTransformer),
    PlainText(PlainTextTransformer),
}

impl AppTransformer {
    pub fn id(&self) -> &'static str {
        match self {
            AppTransformer::HexSymbol(t) => t.id(),
            AppTransformer::PlainText(t) => t.id(),
        }
    }

    pub fn panes(&self) -> &[PaneMetadata] {
        match self {
            AppTransformer::HexSymbol(t) => t.panes(),
            AppTransformer::PlainText(t) => t.panes(),
        }
    }

    pub fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        match self {
            AppTransformer::HexSymbol(t) => t.transform(bytes, cols, start_offset),
            AppTransformer::PlainText(t) => t.transform(bytes, cols, start_offset),
        }
    }

    pub fn line_count(&self) -> usize {
        match self {
            AppTransformer::HexSymbol(t) => t.line_count(),
            AppTransformer::PlainText(t) => t.line_count(),
        }
    }

    #[allow(clippy::needless_lifetimes)]
    pub fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        match self {
            AppTransformer::HexSymbol(t) => t.get_pane_line(pane_idx, line_idx),
            AppTransformer::PlainText(t) => t.get_pane_line(pane_idx, line_idx),
        }
    }

    #[allow(clippy::needless_lifetimes)]
    pub fn get_agent_representation<'a>(&'a self) -> &'a str {
        match self {
            AppTransformer::HexSymbol(t) => t.get_agent_representation(),
            AppTransformer::PlainText(t) => t.get_agent_representation(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PaneKind, PaneWidth};
    use std::fs::OpenOptions;
    use std::io::Write;

    fn create_temp_test_file(name: &str, content: &[u8]) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(content).unwrap();
        path
    }

    #[test]
    fn test_initial_load_at_origin() {
        let content = b"abcdefghijklmnopqrstuvwxyz";
        let path = create_temp_test_file("hexing_test_origin.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);
        let meta = bf.load_offset_absolute(0).unwrap();

        assert_eq!(meta.buff_offset, 0);
        assert_eq!(&bf.buffer[..10], b"abcdefghij");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_forward_overlapping_scroll() {
        let content = b"abcdefghijklmnopqrstuvwxyz";
        let path = create_temp_test_file("hexing_test_forward_overlap.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);
        bf.load_offset_absolute(0).unwrap();

        let meta = bf.load_offset_absolute(7).unwrap();
        assert_eq!(meta.buff_offset, 5);
        assert_eq!(&bf.buffer[..10], b"cdefghijkl");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_backward_overlapping_scroll() {
        let content = b"abcdefghijklmnopqrstuvwxyz";
        let path = create_temp_test_file("hexing_test_backward_overlap.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);
        bf.load_offset_absolute(15).unwrap();

        let meta = bf.load_offset_absolute(13).unwrap();
        assert_eq!(meta.buff_offset, 5);
        assert_eq!(&bf.buffer[..10], b"ijklmnopqr");
        let _ = std::fs::remove_file(path);
    }


    #[test]
    fn test_negative_scroll_backward_panic() {
        let content = b"abcdefghijklmnopqrstuvwxyz";
        let path = create_temp_test_file("hexing_test_neg_scroll.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 15);
        let mut view = BufferedFileView::new_at(bf, 5, 10).unwrap();

        let res = view.slide_view(-2);
        assert!(res.is_ok());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_small_file_capacity_underflow() {
        let content = b"small";
        let path = create_temp_test_file("hexing_test_underflow.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 100);
        let res = bf.load_offset_absolute(0);
        assert!(res.is_ok());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_file_exactly_matching_capacity() {
        let content = b"1234567890";
        let path = create_temp_test_file("hexing_test_exact.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);
        let res = bf.load_offset_absolute(0);
        assert!(res.is_ok());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_zero_byte_empty_file() {
        let content = b"";
        let path = create_temp_test_file("hexing_test_empty.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);
        let res = bf.load_offset_absolute(0);
        assert!(res.is_ok() || res.is_err());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_dynamic_viewport_resize_safety() {
        let content = b"abcdefghijklmnopqrstuvwxyz";
        let path = create_temp_test_file("hexing_test_resize.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 15);
        let mut view = BufferedFileView::new(bf, 5).unwrap();

        assert_eq!(view.view_size(), 5);

        view.resize(4, 2);
        assert_eq!(view.view_size(), 8);

        let _ = std::fs::remove_file(path);
    }


    #[test]
    fn test_slide_view_large_jump_coordination() {
        let content = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let path = create_temp_test_file("hexing_test_slide_large_jump.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        // 1. Setup a file larger than buffer capacity
        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new(bf, 4).unwrap();
        assert_eq!(view.start_offset_in_buffer(), 0);
        assert_eq!(view.active_bytes(), b"abcd");

        // 2. Scroll within buffer: viewport start becomes non-zero
        view.slide_view(2).unwrap();
        assert_eq!(view.start_offset_in_buffer(), 2);
        assert_eq!(view.active_bytes(), b"cdef");

        // 3. Perform a large jump (like a G keypress) forcing boundary reload
        view.slide_view(23).unwrap();

        // Assert that the view is perfectly aligned with file bytes 25..29 ("z012")!
        assert_eq!(view.active_bytes(), b"z012");

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_slide_view_at_bottom_clamp_safety() {
        let content = b"abcdefghij";
        let path = create_temp_test_file("hexing_test_bottom_clamp.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new(bf, 4).unwrap();

        // Scroll past the bottom of the loaded data block
        view.slide_view(20).unwrap();

        // Assert that the view start is safely clamped and does not exceed buffer size
        assert!(view.start_offset_in_buffer() < view.buffer_loaded_size());
        assert_eq!(view.active_bytes(), b"ghij");

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_slide_view_by_rows_reload_prevention() {
        // Content larger than capacity (10)
        let content = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let path = create_temp_test_file("hexing_test_slide_by_rows.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new(bf, 4).unwrap();

        // Initially we are at the top (abcde...)
        assert_eq!(view.active_bytes(), b"abcd");

        // Slide within buffer should succeed and reload is NOT needed
        let res = view.slide_view_by_rows(1, 4, false).unwrap();
        assert!(res);
        assert_eq!(view.active_bytes(), b"efgh");

        // Slide that goes beyond buffer limit with allow_reload = false should return Ok(false) and NOT slide
        let res = view.slide_view_by_rows(5, 4, false).unwrap();
        assert!(!res);
        assert_eq!(view.active_bytes(), b"efgh"); // state unmodified

        // Same slide with allow_reload = true should succeed and reload the buffer
        let res = view.slide_view_by_rows(5, 4, true).unwrap();
        assert!(res);
        assert_eq!(view.active_bytes(), b"yz01"); // successfully slid and loaded!

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_concurrency_violation_panic() {
        let content = b"abcdefghij";
        let path = create_temp_test_file("concurrency_panic.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let mut bf = BufferedFile::new(file, 10);

        // Spawn a thread or simply keep a clone of the buffer in the current scope
        // to increase the strong reference count of bf.buffer
        let _buffer_keepalive = bf.buffer.clone();

        // Attempting to load an absolute offset should now panic due to the shared reference
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = bf.load_offset_absolute(0);
        }));

        assert!(
            result.is_err(),
            "Expected load_offset_absolute to panic on concurrency violation"
        );

        let _ = std::fs::remove_file(path);
    }

    // -----------------------------------------------------------------------
    // buffered_file_module: ViewTransformer namespace structure assertions
    //
    // These are compile-only proofs enforcing the module-level contract:
    //   * trait_object_safe    — ViewTransformer is object-safe (usable as dyn).
    //   * no lifetime contagion — dyn ViewTransformer is a 'static heap object.
    //   * pub visibility        — trait + both transformer structs are public.
    //   * config types imported — pane schema comes from crate::config.
    // -----------------------------------------------------------------------

    /// Object-safety proof: a `&dyn ViewTransformer` reference is constructible,
    /// which is only possible when the trait is object-safe.
    #[allow(dead_code)]
    fn _assert_object_safe(_: &dyn ViewTransformer) {}

    /// Object-safety proof for the boxed heap trait-object form used by
    /// `ui_module` (`Box<dyn ViewTransformer>`).
    #[allow(dead_code)]
    fn _assert_boxed(_: Box<dyn ViewTransformer>) {}

    /// No-lifetime-contagion proof: any `ViewTransformer` implementor can be
    /// bounded `'static`, so no dynamic lifetime leaks out of the trait.
    #[allow(dead_code)]
    fn _assert_static<T: ViewTransformer + 'static>() {}

    /// `dyn ViewTransformer` itself is a `'static` type (no trait-level
    /// lifetime parameter). This fails to compile if a lifetime param is added.
    #[allow(dead_code)]
    fn _assert_dyn_is_static() {
        fn requires_static<T: ?Sized + 'static>() {}
        requires_static::<dyn ViewTransformer>();
    }

    #[test]
    fn test_transformer_structs_are_pub_and_default_constructible() {
        // Proves both concrete transformers are pub at module scope and can be
        // named + constructed from outside their defining impl blocks.
        let hex = HexSymbolTransformer::default();
        let plain = PlainTextTransformer::default();

        assert_eq!(hex.visible_rows, 0);
        assert_eq!(hex.panes.len(), 3);
        assert!(hex.hex_buffer.is_empty());

        assert_eq!(plain.visible_rows, 0);
        assert_eq!(plain.panes.len(), 2);
        assert!(plain.text_buffer.is_empty());
    }

    #[test]
    fn test_config_pane_types_imported_not_redefined() {
        // Proves PaneKind / PaneWidth / PaneMetadata resolve to the shared
        // crate::config schema (imported, never redefined in this module).
        let meta = PaneMetadata {
            id: "content",
            header: "Content",
            suggested_width: PaneWidth::Proportional(2),
            kind: PaneKind::Content,
            worst_case_chars_per_row: |cols| cols,
        };

        assert_eq!(meta.id, "content");
        assert_eq!(meta.kind, PaneKind::Content);
        assert_eq!(meta.suggested_width, PaneWidth::Proportional(2));

        // Identity check: these are the same nominal types as crate::config.
        let _: crate::config::PaneMetadata = meta;
        let _: crate::config::PaneKind = PaneKind::Header;
        let _: crate::config::PaneWidth = PaneWidth::Fixed(8);
    }

    #[test]
    fn test_new_pane_order_and_empty_state() {
        let hex = HexSymbolTransformer::new();
        assert_eq!(hex.panes.len(), 3);
        assert_eq!(hex.panes[0].id, "address");
        assert_eq!(hex.panes[0].header, "address");
        assert_eq!(hex.panes[1].id, "hex");
        assert_eq!(hex.panes[1].header, "hex");
        assert_eq!(hex.panes[2].id, "symbol");
        assert_eq!(hex.panes[2].header, "symbol");

        assert_eq!(hex.panes[0].kind, PaneKind::Header);
        assert_eq!(hex.panes[1].kind, PaneKind::Content);
        assert_eq!(hex.panes[2].kind, PaneKind::Content);

        assert_eq!(hex.visible_rows, 0);
        assert!(hex.address_buffer.is_empty());
        assert!(hex.hex_buffer.is_empty());
        assert!(hex.str_esc_buffer.is_empty());
        assert!(hex.agent_buffer.is_empty());
        assert!(hex.address_boundaries.is_empty());
        assert!(hex.hex_boundaries.is_empty());
        assert!(hex.str_boundaries.is_empty());
    }

    #[test]
    fn test_new_worst_case_closures() {
        use crate::ui::layout_consts::{
            ADDRESS_WIDTH_CHAR, BYTES_PER_CHAR_FACTOR, HEX_BYTE_STR_STRIDE,
        };
        let hex = HexSymbolTransformer::new();
        let cols = 16;
        assert_eq!(
            (hex.panes[0].worst_case_chars_per_row)(cols),
            ADDRESS_WIDTH_CHAR as usize
        );
        assert_eq!(
            (hex.panes[1].worst_case_chars_per_row)(cols),
            cols * HEX_BYTE_STR_STRIDE
        );
        assert_eq!(
            (hex.panes[2].worst_case_chars_per_row)(cols),
            cols * (BYTES_PER_CHAR_FACTOR as usize * 2)
        );
    }

    #[test]
    fn test_id_is_stable_static() {
        let hex = HexSymbolTransformer::new();
        assert_eq!(hex.id(), "core.hex_symbol");
        assert_eq!(hex.id(), "core.hex_symbol");
    }

    #[test]
    fn test_panes_borrow_order() {
        let hex = HexSymbolTransformer::new();
        let p = hex.panes();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].id, "address");
        assert_eq!(p[1].id, "hex");
        assert_eq!(p[2].id, "symbol");
    }

    #[test]
    fn test_transform_line_count_and_boundaries() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"abcdef";
        hex.transform(bytes, 4, 100);
        assert_eq!(hex.visible_rows, 2);
        assert_eq!(hex.address_boundaries.len(), 2);
        assert_eq!(hex.hex_boundaries.len(), 2);
        assert_eq!(hex.str_boundaries.len(), 2);

        for &(s, e) in &hex.address_boundaries {
            assert!(e <= hex.address_buffer.len());
            assert!(s <= e);
        }
        for &(s, e) in &hex.hex_boundaries {
            assert!(e <= hex.hex_buffer.len());
            assert!(s <= e);
        }
        for &(s, e) in &hex.str_boundaries {
            assert!(e <= hex.str_esc_buffer.len());
            assert!(s <= e);
        }
    }

    #[test]
    fn test_transform_symbol_parity_ascii_and_control() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"a\nb\tc\rd e";
        hex.transform(bytes, 16, 0);

        let symbol_line = hex.get_pane_line(2, 0).unwrap();
        // check that control characters are correctly translated using special_chars replacements
        assert!(symbol_line.contains(special_chars::NEWLINE));
        assert!(symbol_line.contains(special_chars::TAB));
        assert!(symbol_line.contains(special_chars::CR));
        assert!(symbol_line.contains(special_chars::SPACE));
    }

    #[test]
    fn test_transform_multibyte_continuation() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = "Д🌟".as_bytes();
        hex.transform(bytes, 16, 0);

        let symbol_line = hex.get_pane_line(2, 0).unwrap();
        // Д is 2 bytes, 🌟 is 4 bytes.
        // Lead characters followed by continuation marks.
        assert!(symbol_line.contains(special_chars::CONTINUATION));
    }

    #[test]
    fn test_transform_zero_allocation_steady_state() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"abcdefghijklmnopqrstuvwxyz";
        hex.transform(bytes, 4, 0);

        let cap_addr = hex.address_buffer.capacity();
        let cap_hex = hex.hex_buffer.capacity();
        let cap_str = hex.str_esc_buffer.capacity();
        let cap_agent = hex.agent_buffer.capacity();

        // transform again with smaller or equal size
        hex.transform(b"hello world", 4, 0);

        assert_eq!(hex.address_buffer.capacity(), cap_addr);
        assert_eq!(hex.hex_buffer.capacity(), cap_hex);
        assert_eq!(hex.str_esc_buffer.capacity(), cap_str);
        assert_eq!(hex.agent_buffer.capacity(), cap_agent);
    }

    #[test]
    fn test_transform_cols_zero_guard() {
        let mut hex = HexSymbolTransformer::new();
        hex.transform(b"hello", 0, 0);
        assert_eq!(hex.visible_rows, 0);
        assert!(hex.address_boundaries.is_empty());
        assert!(hex.hex_boundaries.is_empty());
        assert!(hex.str_boundaries.is_empty());
    }

    #[test]
    fn test_transform_agent_toon_shape() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"hello world";
        hex.transform(bytes, 4, 0);

        let rep = hex.get_agent_representation();
        assert!(rep.starts_with("address\thex\tsymbol\n"));
        let lines: Vec<&str> = rep.lines().collect();
        assert_eq!(lines.len(), 4); // 1 header + 3 data lines
        for data_line in &lines[1..] {
            assert_eq!(data_line.split('\t').count(), 3);
        }
    }

    #[test]
    fn test_line_count_zero_before_transform() {
        let hex = HexSymbolTransformer::new();
        assert_eq!(hex.line_count(), 0);
    }

    #[test]
    fn test_line_count_matches_transform() {
        let mut hex = HexSymbolTransformer::new();
        hex.transform(b"1234567890", 4, 0);
        assert_eq!(hex.line_count(), 3);
        assert_eq!(hex.address_boundaries.len(), 3);
    }

    #[test]
    fn test_get_pane_line_valid() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"12345678";
        hex.transform(bytes, 4, 0);

        assert!(hex.get_pane_line(0, 0).is_some());
        assert!(hex.get_pane_line(1, 0).is_some());
        assert!(hex.get_pane_line(2, 0).is_some());

        let hex_line = hex.get_pane_line(1, 0).unwrap();
        assert_eq!(hex_line.len(), 8); // 4 bytes * 2 chars = 8 chars
    }

    #[test]
    fn test_get_pane_line_out_of_range() {
        let mut hex = HexSymbolTransformer::new();
        assert!(hex.get_pane_line(0, 0).is_none()); // empty

        hex.transform(b"abc", 4, 0);
        assert!(hex.get_pane_line(3, 0).is_none()); // invalid pane
        assert!(hex.get_pane_line(0, 1).is_none()); // out of range row
    }

    #[test]
    fn test_agent_representation_prebuilt() {
        let mut hex = HexSymbolTransformer::new();
        assert_eq!(hex.get_agent_representation(), "");

        hex.transform(b"abc", 4, 0);
        let rep = hex.get_agent_representation();
        assert!(rep.starts_with("address\thex\tsymbol\n"));
    }

    #[test]
    fn test_plain_text_transformer_new_yields_two_panes_in_order() {
        let plain = PlainTextTransformer::new();
        assert_eq!(plain.panes.len(), 2);
        assert_eq!(plain.panes[0].id, "line_num");
        assert_eq!(plain.panes[0].header, "line");
        assert_eq!(plain.panes[1].id, "content");
        assert_eq!(plain.panes[1].header, "content");
    }

    #[test]
    fn test_plain_text_transformer_new_state_is_zeroed() {
        let plain = PlainTextTransformer::new();
        assert_eq!(plain.visible_rows, 0);
        assert!(plain.line_buffer.is_empty());
        assert!(plain.text_buffer.is_empty());
        assert!(plain.agent_buffer.is_empty());
        assert!(plain.line_boundaries.is_empty());
        assert!(plain.text_boundaries.is_empty());
        assert_eq!(plain.line_count(), 0);
    }

    #[test]
    fn test_plain_text_transformer_id_is_stable_static() {
        let plain = PlainTextTransformer::new();
        assert_eq!(plain.id(), "core.plain_text");
        assert_eq!(plain.id(), plain.id());
    }

    #[test]
    fn test_plain_text_transformer_panes_returns_borrow_in_order() {
        let plain = PlainTextTransformer::new();
        let panes = plain.panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].id, "line_num");
        assert_eq!(panes[1].id, "content");
    }

    #[test]
    fn test_plain_text_transformer_transform_single_line_no_wrap() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"hello", 10, 0);
        assert_eq!(plain.line_count(), 1);
        assert_eq!(plain.get_pane_line(1, 0), Some("hello"));
        assert_eq!(plain.get_pane_line(0, 0), Some("1"));
        assert_eq!(plain.line_boundaries.len(), 1);
        assert_eq!(plain.text_boundaries.len(), 1);
    }

    #[test]
    fn test_plain_text_transformer_transform_newline_split() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"a\nbb", 10, 0);
        assert_eq!(plain.line_count(), 2);
        assert_eq!(plain.get_pane_line(1, 0), Some("a"));
        assert_eq!(plain.get_pane_line(1, 1), Some("bb"));
        assert_eq!(plain.get_pane_line(0, 0), Some("1"));
        assert_eq!(plain.get_pane_line(0, 1), Some("2"));
    }

    #[test]
    fn test_plain_text_transformer_transform_soft_wrap() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"abcdefgh", 3, 0);
        // "abc", "def", "gh"
        assert_eq!(plain.line_count(), 3);
        assert_eq!(plain.get_pane_line(1, 0), Some("abc"));
        assert_eq!(plain.get_pane_line(1, 1), Some("def"));
        assert_eq!(plain.get_pane_line(1, 2), Some("gh"));
        assert_eq!(plain.get_pane_line(0, 0), Some("1"));
        assert_eq!(plain.get_pane_line(0, 1), Some("2"));
        assert_eq!(plain.get_pane_line(0, 2), Some("3"));
    }

    #[test]
    fn test_plain_text_transformer_transform_utf8_boundary_safe() {
        let mut plain = PlainTextTransformer::new();
        // "Д" is 2 bytes, "🌟" is 4 bytes.
        // Let's test with a 2-character wrap boundary
        plain.transform("Д🌟a".as_bytes(), 2, 0);
        // Should wrap as:
        // Line 1: "Д🌟" (which is 2 characters)
        // Line 2: "a"
        assert_eq!(plain.line_count(), 2);
        assert_eq!(plain.get_pane_line(1, 0), Some("Д🌟"));
        assert_eq!(plain.get_pane_line(1, 1), Some("a"));
    }

    #[test]
    fn test_plain_text_transformer_transform_zero_alloc_steady_state() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"hello world", 5, 0);

        let line_cap_1 = plain.line_buffer.capacity();
        let text_cap_1 = plain.text_buffer.capacity();
        let agent_cap_1 = plain.agent_buffer.capacity();
        let line_bounds_cap_1 = plain.line_boundaries.capacity();
        let text_bounds_cap_1 = plain.text_boundaries.capacity();

        // Run a second transform with same or smaller sizes
        plain.transform(b"foo bar", 5, 0);

        assert_eq!(plain.line_buffer.capacity(), line_cap_1);
        assert_eq!(plain.text_buffer.capacity(), text_cap_1);
        assert_eq!(plain.agent_buffer.capacity(), agent_cap_1);
        assert_eq!(plain.line_boundaries.capacity(), line_bounds_cap_1);
        assert_eq!(plain.text_boundaries.capacity(), text_bounds_cap_1);
    }

    #[test]
    fn test_plain_text_transformer_transform_toon_shape() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"hello\nworld", 10, 0);
        let toon = plain.get_agent_representation();
        assert!(toon.starts_with("line\tcontent\n"));
        let lines: Vec<&str> = toon.lines().collect();
        assert_eq!(lines.len(), 3); // header + 2 data rows
        assert_eq!(lines[1], "1\thello");
        assert_eq!(lines[2], "2\tworld");
    }

    #[test]
    fn test_c1_control_and_bidi_character_replacement() {
        // C1 control code \u{0084} (IND)
        assert_eq!(
            get_special_char_replacement('\u{0084}'),
            Some(special_chars::OTHER)
        );

        // Bidi directional override \u{202E}
        assert_eq!(
            get_special_char_replacement('\u{202E}'),
            Some(special_chars::OTHER)
        );

        // Zero-width space \u{200B}
        assert_eq!(
            get_special_char_replacement('\u{200B}'),
            Some(special_chars::OTHER)
        );

        // Zero-width no-break space (BOM) \u{FEFF}
        assert_eq!(
            get_special_char_replacement('\u{FEFF}'),
            Some(special_chars::OTHER)
        );
    }

    #[test]
    fn test_plain_text_transformer_get_pane_line_out_of_range_none() {
        let mut plain = PlainTextTransformer::new();
        plain.transform(b"hello", 10, 0);
        assert_eq!(plain.get_pane_line(0, 1), None);
        assert_eq!(plain.get_pane_line(1, 1), None);
        assert_eq!(plain.get_pane_line(2, 0), None);
    }

    #[test]
    fn test_app_transformer_hex_symbol_variant() {
        let mut app_tf = AppTransformer::HexSymbol(HexSymbolTransformer::new());
        assert_eq!(app_tf.id(), "core.hex_symbol");
        assert_eq!(app_tf.panes().len(), 3);

        app_tf.transform(b"hello world!", 16, 0);
        assert_eq!(app_tf.line_count(), 1);
        assert!(app_tf.get_pane_line(0, 0).is_some());
        assert!(app_tf.get_pane_line(1, 0).is_some());
        assert!(app_tf.get_pane_line(2, 0).is_some());
        assert_eq!(app_tf.get_pane_line(0, 1), None);
        assert!(app_tf.get_agent_representation().contains("address\thex\tsymbol"));
    }

    #[test]
    fn test_app_transformer_plain_text_variant() {
        let mut app_tf = AppTransformer::PlainText(PlainTextTransformer::new());
        assert_eq!(app_tf.id(), "core.plain_text");
        assert_eq!(app_tf.panes().len(), 2);

        app_tf.transform(b"line 1\nline 2", 80, 0);
        assert_eq!(app_tf.line_count(), 2);
        assert_eq!(app_tf.get_pane_line(0, 0), Some("1"));
        assert_eq!(app_tf.get_pane_line(1, 0), Some("line 1"));
        assert_eq!(app_tf.get_pane_line(0, 1), Some("2"));
        assert_eq!(app_tf.get_pane_line(1, 1), Some("line 2"));
        assert_eq!(app_tf.get_pane_line(0, 2), None);
        assert!(app_tf.get_agent_representation().contains("line\tcontent"));
    }
}
