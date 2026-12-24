use std::cmp::min;
use std::convert::TryInto;
#[allow(unused_imports)]
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub use crate::search::GrepMatch;
pub use crate::transformer::{SpanDescriptor, ViewTransformer};
use crate::{Error, Result};

// TODO: (Hristo) Figure out what actually needs to be pub for this to be used as stand alone crate

pub mod size {
    pub const KB: u64 = crate::config::BYTES_PER_KB;
    pub const MB: u64 = crate::config::BYTES_PER_MB;
    pub const GB: u64 = crate::config::BYTES_PER_GB;
    pub const TB: u64 = crate::config::BYTES_PER_TB;

    /// Parses decimal integers, `0x`/`0X` hex offsets, or human byte sizes
    /// (`B`, `K`/`KB`/`KiB`, `M`/`MB`/`MiB`, `G`/`GB`/`GiB`, `T`/`TB`/`TiB`)
    /// using exact checked `u128` integer math (zero floating-point coercion).
    ///
    /// Precedence:
    /// 1. `0x`/`0X` prefix is checked first (strict hex digits only; rejects
    ///    suffixes like `0x10K`, and parses `0x10B` as `267`).
    /// 2. Longest unit suffix is matched first (case-insensitive) against an
    ///    unsigned base-10 integer prefix.
    /// 3. Rejects empty strings, leading `+`/`-`, NaN/Inf, and `u64` overflow.
    pub fn parse_offset_or_size(input: &str) -> std::result::Result<u64, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("offset/size cannot be empty".to_string());
        }
        if trimmed.starts_with('-') || trimmed.starts_with('+') {
            return Err(format!(
                "invalid offset/size '{}': must be a non-negative integer, 0x-hex, or size unit",
                trimmed
            ));
        }

        if let Some(hex_body) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            if hex_body.is_empty() || !hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("invalid hex offset '{}'", trimmed));
            }
            return u64::from_str_radix(hex_body, 16)
                .map_err(|_| format!("hex offset '{}' overflows u64", trimmed));
        }

        let upper = trimmed.to_ascii_uppercase();
        const UNITS: &[(&str, u128)] = &[
            ("TIB", TB as u128),
            ("GIB", GB as u128),
            ("MIB", MB as u128),
            ("KIB", KB as u128),
            ("TB", TB as u128),
            ("GB", GB as u128),
            ("MB", MB as u128),
            ("KB", KB as u128),
            ("T", TB as u128),
            ("G", GB as u128),
            ("M", MB as u128),
            ("K", KB as u128),
            ("B", 1),
        ];

        let mut num_str = upper.as_str();
        let mut multiplier: u128 = 1;
        for &(suffix, mult) in UNITS {
            if let Some(prefix) = upper.strip_suffix(suffix) {
                num_str = prefix.trim_end();
                multiplier = mult;
                break;
            }
        }

        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid offset/size '{}'", trimmed));
        }

        let base = num_str
            .parse::<u128>()
            .map_err(|_| format!("invalid numeric value in '{}'", trimmed))?;
        let total = base
            .checked_mul(multiplier)
            .ok_or_else(|| format!("offset/size '{}' overflows u64", trimmed))?;
        u64::try_from(total).map_err(|_| format!("offset/size '{}' overflows u64", trimmed))
    }

    pub fn parse_size(size_str: &str) -> Option<u64> {
        parse_offset_or_size(size_str).ok()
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
            .ok_or(Error::DebugBuffRangeErr)?;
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

        let absolute_offset_start = if offset >= 0 {
            self.buffer_start_offset_in_file.saturating_add(offset as u64)
        } else {
            self.buffer_start_offset_in_file.saturating_sub(offset.unsigned_abs())
        };
        self.load_offset_absolute(absolute_offset_start)
    }

    pub fn load_offset_absolute(&mut self, offset: u64) -> Result<ReadMeta> {
        let buffer_capacity_usize = self.buffer.capacity();
        let buffer_capacity = buffer_capacity_usize as u64;

        if self.size > 0 && (self.size as u64) < buffer_capacity {
            let offset_in_buffer: usize =
                std::cmp::min(offset as usize, self.size.saturating_sub(1));
            return Ok(ReadMeta {
                bytes_read: self.size,
                buff_offset: offset_in_buffer,
            });
        }

        let file_len = self.file.metadata()?.len();
        let (absolute_offset_start, offset_in_file, new_data_start, new_data_end, overlap_size) =
            self.calculate_overlap_params(offset, file_len, buffer_capacity)?;

        let mut_buffer = std::sync::Arc::get_mut(&mut self.buffer)
            .ok_or(Error::DebugBuffRangeErr)?;
        let new_data_range = &mut mut_buffer[new_data_start..new_data_end];

        let mut bytes_read: usize = 0;
        if !new_data_range.is_empty() {
            self.file.seek(SeekFrom::Start(offset_in_file))?;
            bytes_read = Self::read_fill_buffer(&mut self.file, new_data_range)?;
        }

        let overlap_size_usize: usize = overlap_size.try_into()?;
        let new_size = bytes_read + overlap_size_usize;

        self.update_after_read(new_size, absolute_offset_start);

        let max_offset = new_size.saturating_sub(1);
        let offset_in_buffer: usize = std::cmp::min(
            (offset - absolute_offset_start).try_into()?,
            max_offset,
        );

        Ok(ReadMeta {
            bytes_read: new_size,
            buff_offset: offset_in_buffer,
        })
    }

    fn calculate_overlap_params(
        &mut self,
        offset: u64,
        file_len: u64,
        buffer_capacity: u64,
    ) -> Result<(u64, u64, usize, usize, u64)> {
        let b_view_size = buffer_capacity / 2;
        let buff_absolute_start = self.buffer_start_offset_in_file;
        let buff_absolute_end = buff_absolute_start + buffer_capacity;
        let absolute_offset_start = if file_len <= buffer_capacity {
            0
        } else {
            min(offset.saturating_sub(b_view_size), file_len - buffer_capacity)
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

        Ok((
            absolute_offset_start,
            offset_in_file,
            new_data_start,
            new_data_end,
            overlap_size,
        ))
    }

    pub fn load_next(&mut self) -> Result<ReadMeta> {
        let file_offset_before_read = self.file.stream_position()?;
        let mut_buffer = std::sync::Arc::get_mut(&mut self.buffer)
            .ok_or(Error::DebugBuffRangeErr)?;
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

pub fn is_bidi_or_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

pub fn get_special_char_replacement(ch: char) -> Option<&'static str> {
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

#[allow(clippy::large_enum_variant)]
enum ViewBacking {
    Legacy(BufferedFile),
    Backing {
        backing: crate::backing::FileBacking,
        viewport_offset: u64,
        viewport_scratch: Vec<u8>,
        viewport_len: usize,
        window_start: u64,
        window_len: usize,
    },
}

fn try_reserve_window_buf(buf: &mut Vec<u8>, target: usize, minimum: usize) -> Result<usize> {
    if buf.len() >= target {
        return Ok(target);
    }
    let extra = target.saturating_sub(buf.len());
    if buf.try_reserve_exact(extra).is_ok() {
        buf.resize(target, 0);
        return Ok(target);
    }
    if minimum < target {
        if buf.len() >= minimum {
            return Ok(minimum);
        }
        let min_extra = minimum.saturating_sub(buf.len());
        buf.try_reserve_exact(min_extra).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                format!("Viewport window allocation failed for {} bytes", minimum),
            )
        })?;
        buf.resize(minimum, 0);
        return Ok(minimum);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::OutOfMemory,
        format!("Viewport window allocation failed for {} bytes", target),
    )
    .into())
}

pub struct BufferedFileView {
    source: ViewBacking,
    start: usize,
    size: usize,
}

impl BufferedFileView {
    /// Constructs a `BufferedFileView` backed by a 3-mode [`crate::backing::FileBacking`]
    /// (`HeapSnapshot` | `Mmap` | `PagedPread`) with a 1 MiB sliding read-ahead window
    /// on `PagedPread` and zero steady-state allocations per frame.
    pub fn from_backing(
        backing: crate::backing::FileBacking,
        size: usize,
        at: u64,
    ) -> Result<BufferedFileView> {
        let file_len = backing.file_size();
        let max_start = file_len.saturating_sub(size as u64);
        let clamped_offset = at.min(max_start);
        let mut viewport_scratch = Vec::new();
        if backing.backing_kind() == crate::backing::BackingKind::PagedPread && size > 0 {
            let capped_file = file_len.min(usize::MAX as u64) as usize;
            let target = size.max(crate::config::DEFAULT_PREAD_WINDOW_BYTES.min(capped_file));
            let _ = try_reserve_window_buf(&mut viewport_scratch, target, size);
        }

        let mut view = BufferedFileView {
            source: ViewBacking::Backing {
                backing,
                viewport_offset: clamped_offset,
                viewport_scratch,
                viewport_len: 0,
                window_start: 0,
                window_len: 0,
            },
            start: 0,
            size,
        };
        view.refresh_backing_viewport()?;
        Ok(view)
    }

    #[inline]
    pub fn backing_kind(&self) -> Option<crate::backing::BackingKind> {
        match &self.source {
            ViewBacking::Legacy(_) => None,
            ViewBacking::Backing { backing, .. } => Some(backing.backing_kind()),
        }
    }

    #[inline]
    pub fn backing(&self) -> Option<&crate::backing::FileBacking> {
        match &self.source {
            ViewBacking::Legacy(_) => None,
            ViewBacking::Backing { backing, .. } => Some(backing),
        }
    }

    #[inline]
    pub fn backing_mut(&mut self) -> Option<&mut crate::backing::FileBacking> {
        match &mut self.source {
            ViewBacking::Legacy(_) => None,
            ViewBacking::Backing { backing, .. } => Some(backing),
        }
    }

    /// Updates viewport byte capacity (`cols * rows`) without triggering backing I/O.
    #[inline]
    pub fn set_view_dimensions_no_io(&mut self, cols: usize, rows: usize) {
        self.size = cols.saturating_mul(rows);
    }

    /// Returns true if a `FileBacking` view has no direct slice and an invalidated
    /// read window despite a non-empty file and viewport (e.g. after `check_freshness`).
    #[inline]
    pub fn needs_viewport_resync(&self) -> bool {
        match &self.source {
            ViewBacking::Legacy(_) => false,
            ViewBacking::Backing {
                backing,
                viewport_offset,
                viewport_len,
                window_len,
                ..
            } => {
                self.size > 0
                    && backing.file_size() > 0
                    && backing.borrow_slice(*viewport_offset, *viewport_len).is_none()
                    && *window_len == 0
            }
        }
    }

    /// Returns the `[start, end)` byte range currently resident in memory/window
    /// (used by `gb` / `gB` JumpToBufferTop / JumpToBufferBottom across all 3 backings).
    #[inline]
    pub fn resident_window_range(&self) -> (u64, u64) {
        match &self.source {
            ViewBacking::Legacy(bf) => (
                bf.buffer_start_offset_in_file,
                bf.buffer_start_offset_in_file.saturating_add(bf.size as u64),
            ),
            ViewBacking::Backing {
                backing,
                window_start,
                window_len,
                viewport_offset,
                viewport_len,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot | crate::backing::BackingKind::Mmap => {
                    (0, backing.file_size())
                }
                crate::backing::BackingKind::PagedPread => {
                    if *window_len > 0 {
                        (*window_start, window_start.saturating_add(*window_len as u64))
                    } else {
                        (
                            *viewport_offset,
                            viewport_offset.saturating_add(*viewport_len as u64),
                        )
                    }
                }
            },
        }
    }

    /// Invalidates any cached `PagedPread` read-ahead window (e.g., after external
    /// disk mutation is detected during `check_freshness`).
    #[inline]
    pub fn invalidate_read_window(&mut self) {
        if let ViewBacking::Backing { window_len, .. } = &mut self.source {
            *window_len = 0;
        }
    }

    /// Populates viewport metadata/scratch directly from a pre-loaded private RAM slice
    /// (such as a covering `PinnedRegion`), bypassing backing `pread` and `stat` syscalls.
    pub fn sync_viewport_from_slice(&mut self, offset: u64, slice: &[u8]) {
        let ViewBacking::Backing {
            backing,
            viewport_offset,
            viewport_scratch,
            viewport_len,
            window_start,
            window_len,
        } = &mut self.source
        else {
            return;
        };
        let count = slice.len().min(self.size);
        *viewport_offset = offset;
        if backing.borrow_slice(offset, count).is_none() {
            if count > 0 && try_reserve_window_buf(viewport_scratch, count, count).is_ok() {
                viewport_scratch[..count].copy_from_slice(&slice[..count]);
                *window_start = offset;
                *window_len = count;
            } else if count == 0 {
                *window_start = offset;
                *window_len = 0;
            }
        }
        *viewport_len = count;
    }

    fn refresh_backing_viewport(&mut self) -> Result<()> {
        let ViewBacking::Backing {
            backing,
            viewport_offset,
            viewport_scratch,
            viewport_len,
            window_start,
            window_len,
        } = &mut self.source
        else {
            return Ok(());
        };

        backing.guard_before_read()?;
        let file_len = backing.file_size();
        let max_start = file_len.saturating_sub(self.size as u64);
        if *viewport_offset > max_start {
            *viewport_offset = max_start;
        }
        let vp_start = *viewport_offset;
        let remaining = file_len.saturating_sub(vp_start);
        let desired = (self.size as u64).min(remaining) as usize;

        if desired == 0 {
            *viewport_len = 0;
            return Ok(());
        }
        if let Some(slice) = backing.borrow_slice(vp_start, desired) {
            *viewport_len = slice.len();
            return Ok(());
        }

        // Fast path: viewport fits inside the cached 1 MiB PagedPread window (0 syscalls, 0 allocs).
        let vp_end = vp_start.saturating_add(desired as u64);
        let win_end = (*window_start).saturating_add(*window_len as u64);
        if *window_len > 0 && vp_start >= *window_start && vp_end <= win_end {
            *viewport_len = desired;
            return Ok(());
        }

        let capped_file = file_len.min(usize::MAX as u64) as usize;
        let default_win = crate::config::DEFAULT_PREAD_WINDOW_BYTES;
        let target_win = desired.max(default_win.min(capped_file));
        if viewport_scratch.capacity() > default_win.saturating_mul(2) && target_win <= default_win {
            viewport_scratch.truncate(default_win);
            viewport_scratch.shrink_to_fit();
        }
        let alloc_len = try_reserve_window_buf(viewport_scratch, target_win, desired)?;
        let half_slack = alloc_len.saturating_sub(desired) / 2;
        let max_win_start = file_len.saturating_sub(alloc_len as u64);
        let raw_win_start = vp_start.saturating_sub(half_slack as u64).min(max_win_start);
        let aligned_start = crate::os_io::page_align_down(raw_win_start);
        let new_win_start = if aligned_start.saturating_add(alloc_len as u64) >= vp_end {
            aligned_start
        } else {
            raw_win_start
        };
        let read_len = (file_len.saturating_sub(new_win_start)).min(alloc_len as u64) as usize;

        let n = backing.read_chunk_at(new_win_start, &mut viewport_scratch[..read_len])?;
        *window_start = new_win_start;
        *window_len = n;
        let rel = vp_start.saturating_sub(new_win_start) as usize;
        *viewport_len = n.saturating_sub(rel).min(desired);
        Ok(())
    }

    #[inline]
    pub fn shared_buffer(&self) -> std::sync::Arc<Vec<u8>> {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.buffer.clone(),
            ViewBacking::Backing { backing, .. } => backing
                .shared_snapshot()
                .unwrap_or_else(|| std::sync::Arc::new(self.active_bytes().to_vec())),
        }
    }

    #[inline]
    pub fn viewport_start_offset(&self) -> u64 {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.buffer_start_offset_in_file + self.start as u64,
            ViewBacking::Backing {
                viewport_offset, ..
            } => *viewport_offset,
        }
    }

    #[inline]
    pub fn viewport_end_offset(&self) -> u64 {
        self.viewport_start_offset().saturating_add(self.size as u64)
    }

    #[inline]
    pub fn view_size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn active_bytes_len(&self) -> usize {
        self.data_end().saturating_sub(self.start_offset_in_buffer())
    }

    #[inline]
    pub fn start_offset_in_buffer(&self) -> usize {
        match &self.source {
            ViewBacking::Legacy(_) => self.start,
            ViewBacking::Backing {
                backing,
                viewport_offset,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot => *viewport_offset as usize,
                crate::backing::BackingKind::Mmap | crate::backing::BackingKind::PagedPread => 0,
            },
        }
    }

    #[inline]
    pub fn file_size(&self) -> std::io::Result<u64> {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.file_size(),
            ViewBacking::Backing { backing, .. } => Ok(backing.file_size()),
        }
    }

    #[inline]
    pub fn buffer_offset(&self) -> u64 {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.buffer_start_offset_in_file,
            ViewBacking::Backing {
                backing,
                viewport_offset,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot => 0,
                crate::backing::BackingKind::Mmap | crate::backing::BackingKind::PagedPread => {
                    *viewport_offset
                }
            },
        }
    }

    #[inline]
    pub fn buffer_loaded_size(&self) -> usize {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.size,
            ViewBacking::Backing {
                backing,
                viewport_len,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot => backing.file_size() as usize,
                crate::backing::BackingKind::Mmap | crate::backing::BackingKind::PagedPread => {
                    *viewport_len
                }
            },
        }
    }

    #[inline]
    pub fn buffer_capacity(&self) -> usize {
        match &self.source {
            ViewBacking::Legacy(bf) => bf.buffer.len(),
            ViewBacking::Backing {
                backing,
                viewport_scratch,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot | crate::backing::BackingKind::Mmap => {
                    backing.file_size().min(usize::MAX as u64) as usize
                }
                crate::backing::BackingKind::PagedPread => viewport_scratch.capacity(),
            },
        }
    }

    #[inline]
    pub fn active_bytes(&self) -> &[u8] {
        match &self.source {
            ViewBacking::Legacy(bf) => &bf.buffer[self.start..self.data_end()],
            ViewBacking::Backing {
                backing,
                viewport_offset,
                viewport_scratch,
                viewport_len,
                window_start,
                window_len,
            } => backing
                .borrow_slice(*viewport_offset, *viewport_len)
                .unwrap_or_else(|| {
                    let valid_end = (*window_len).min(viewport_scratch.len());
                    let rel = viewport_offset.saturating_sub(*window_start) as usize;
                    let start = rel.min(valid_end);
                    let end = start.saturating_add(*viewport_len).min(valid_end);
                    &viewport_scratch[start..end]
                }),
        }
    }

    /// Resizes the viewport to fit the terminal dimensions.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let new_size = cols.saturating_mul(rows);
        if new_size != self.size {
            self.size = new_size;
            let _ = self.refresh_backing_viewport();
        }
    }

    /// Calculates the absolute file offset for the start of a given visible row.
    #[inline]
    pub fn row_start_offset(&self, row_idx: usize, cols: usize) -> u64 {
        self.viewport_start_offset()
            .saturating_add((row_idx as u64).saturating_mul(cols as u64))
    }

    pub fn new(buff_file: BufferedFile, size: usize) -> Result<BufferedFileView> {
        BufferedFileView::new_at(buff_file, size, 0)
    }

    pub fn new_at(mut buff_file: BufferedFile, size: usize, at: u64) -> Result<BufferedFileView> {
        let load_meta = buff_file.load_offset_absolute(at)?;
        Ok(BufferedFileView {
            source: ViewBacking::Legacy(buff_file),
            start: load_meta.buff_offset,
            size,
        })
    }

    #[inline]
    pub fn data_end(&self) -> usize {
        match &self.source {
            ViewBacking::Legacy(bf) => {
                let total_file_buff_end = bf.size;
                let full_view_end = self.start + self.size;
                full_view_end.min(total_file_buff_end)
            }
            ViewBacking::Backing {
                backing,
                viewport_offset,
                viewport_len,
                ..
            } => match backing.backing_kind() {
                crate::backing::BackingKind::HeapSnapshot => {
                    (*viewport_offset as usize).saturating_add(*viewport_len)
                }
                crate::backing::BackingKind::Mmap | crate::backing::BackingKind::PagedPread => {
                    *viewport_len
                }
            },
        }
    }

    pub fn slide_view_to(&mut self, target_offset: u64) -> Result<()> {
        let file_len = self.file_size().unwrap_or(0);
        let max_start = file_len.saturating_sub(self.size as u64);
        let current_abs_start = self.viewport_start_offset();
        let new_abs_start = target_offset.min(max_start);

        if let ViewBacking::Backing {
            viewport_offset, ..
        } = &mut self.source
        {
            *viewport_offset = new_abs_start;
            return self.refresh_backing_viewport();
        }

        let ViewBacking::Legacy(bf) = &mut self.source else {
            return Ok(());
        };

        if bf.is_fully_loaded()? {
            let limit = bf.size.saturating_sub(self.size);
            self.start = min(new_abs_start as usize, limit);
            return Ok(());
        }

        let buff_start = bf.buffer_start_offset_in_file;
        let buff_end = buff_start + bf.size as u64;
        let new_view_end = new_abs_start + self.size as u64;

        let triggers_reload = (new_abs_start < buff_start && !bf.is_at_top()?)
            || (new_view_end > buff_end && !bf.is_at_bottom()?);

        if triggers_reload {
            let read_meta = bf.load_offset_absolute(new_abs_start)?;
            self.start = read_meta.buff_offset;
        } else if new_abs_start >= current_abs_start {
            let shift = (new_abs_start - current_abs_start) as usize;
            let limit = bf.size.saturating_sub(self.size);
            self.start = min(self.start.saturating_add(shift), limit);
        } else {
            let shift = (current_abs_start - new_abs_start) as usize;
            self.start = self.start.saturating_sub(shift);
        }

        Ok(())
    }

    pub fn slide_view(&mut self, by_bytes: i64) -> Result<()> {
        let current_abs_start = self.viewport_start_offset();
        let new_target = if by_bytes >= 0 {
            current_abs_start.saturating_add(by_bytes as u64)
        } else {
            current_abs_start.saturating_sub(by_bytes.unsigned_abs())
        };
        self.slide_view_to(new_target)
    }

    pub fn set_viewport_start(&mut self, target_offset: u64) -> Result<()> {
        self.slide_view_to(target_offset)
    }

    pub fn will_slide_reload(&self, by_bytes: i64) -> Result<bool> {
        let file_len = self.file_size().unwrap_or(0);
        let max_start = file_len.saturating_sub(self.size as u64);
        let current_abs_start = self.viewport_start_offset();

        let new_abs_start = if by_bytes >= 0 {
            current_abs_start.saturating_add(by_bytes as u64).min(max_start)
        } else {
            current_abs_start.saturating_sub(by_bytes.unsigned_abs())
        };

        let bf = match &self.source {
            ViewBacking::Backing {
                backing,
                window_start,
                window_len,
                ..
            } => {
                return Ok(match backing.backing_kind() {
                    crate::backing::BackingKind::HeapSnapshot => false,
                    crate::backing::BackingKind::Mmap if !backing.is_stale() => false,
                    crate::backing::BackingKind::Mmap |
                    crate::backing::BackingKind::PagedPread => {
                        let remaining = file_len.saturating_sub(new_abs_start);
                        let desired = (self.size as u64).min(remaining);
                        if desired == 0 {
                            false
                        } else {
                            let win_end = (*window_start).saturating_add(*window_len as u64);
                            *window_len == 0
                                || new_abs_start < *window_start
                                || new_abs_start.saturating_add(desired) > win_end
                        }
                    }
                });
            }
            ViewBacking::Legacy(bf) => bf,
        };

        if bf.is_fully_loaded()? {
            return Ok(false);
        }

        let buff_start = bf.buffer_start_offset_in_file;
        let buff_end = buff_start + bf.size as u64;
        let new_view_end = new_abs_start + self.size as u64;

        let triggers_reload = (new_abs_start < buff_start && !bf.is_at_top()?)
            || (new_view_end > buff_end && !bf.is_at_bottom()?);

        Ok(triggers_reload)
    }

    pub fn slide_view_by_bytes(
        &mut self,
        by_bytes: i64,
        allow_reload: bool,
    ) -> Result<bool> {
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

// Note: ViewTransformer trait definition has migrated to `crate::transformer::ViewTransformer`.

/// Concrete [`ViewTransformer`] that formats bytes into parallel Address, Hex,
pub use crate::transformer::HexSymbolTransformer;

pub use crate::transformer::PlainTextTransformer;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PaneKind, PaneMetadata, PaneWidth};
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
        assert!(res.is_ok(), "Expected loading offset 0 on empty file to succeed, got: {:?}", res);
        assert_eq!(bf.size, 0, "Empty file loaded size must be 0");
        assert!(bf.is_fully_loaded().unwrap(), "Empty file must be fully loaded");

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
    fn test_slide_view_by_bytes_reload_prevention() {
        // Content larger than capacity (10)
        let content = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let path = create_temp_test_file("hexing_test_slide_by_rows.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new(bf, 4).unwrap();

        // Initially we are at the top (abcde...)
        assert_eq!(view.active_bytes(), b"abcd");

        // Slide within buffer should succeed and reload is NOT needed (1 row = 4 bytes)
        let res = view.slide_view_by_bytes(4, false).unwrap();
        assert!(res);
        assert_eq!(view.active_bytes(), b"efgh");

        // Slide that goes beyond buffer limit with allow_reload = false should return Ok(false) and NOT slide (5 rows = 20 bytes)
        let res = view.slide_view_by_bytes(20, false).unwrap();
        assert!(!res);
        assert_eq!(view.active_bytes(), b"efgh"); // state unmodified

        // Same slide with allow_reload = true should succeed and reload the buffer
        let res = view.slide_view_by_bytes(20, true).unwrap();
        assert!(res);
        assert_eq!(view.active_bytes(), b"yz01"); // successfully slid and loaded!

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_buffered_file_view_from_backing_all_three_modes_and_invariants() {
        let content = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let path = create_temp_test_file("view_backing_modes.bin", content);

        for (mode, expected_kind) in [
            (crate::backing::BackingMode::Snapshot, crate::backing::BackingKind::HeapSnapshot),
            (crate::backing::BackingMode::Mmap, crate::backing::BackingKind::Mmap),
            (crate::backing::BackingMode::PagedPread, crate::backing::BackingKind::PagedPread),
        ] {
            let cfg = crate::backing::BackingConfig {
                mode,
                ..Default::default()
            };
            let backing = crate::backing::FileBacking::open(&path, &cfg).unwrap();
            let mut view = BufferedFileView::from_backing(backing, 8, 0).unwrap();
            assert_eq!(view.backing_kind(), Some(expected_kind));
            assert_eq!(view.active_bytes(), b"01234567");
            assert_eq!(view.buffer_offset() + view.data_end() as u64, 8);
            assert_eq!(view.active_bytes_len(), 8);

            let initial_cap = view.buffer_capacity();
            view.slide_view_to(10).unwrap();
            assert_eq!(view.active_bytes(), b"abcdefgh");
            assert_eq!(view.viewport_start_offset(), 10);
            assert_eq!(view.buffer_offset() + view.data_end() as u64, 18);
            assert_eq!(view.row_start_offset(1, 4), 14);
            assert!(view.shared_buffer().len() >= view.buffer_loaded_size());

            // Resize viewport and confirm steady-state scratch capacity is retained for PagedPread.
            view.resize(4, 3);
            assert_eq!(view.active_bytes(), b"abcdefghijkl");
            if expected_kind == crate::backing::BackingKind::PagedPread {
                assert_eq!(view.buffer_capacity(), initial_cap);
            }
            // Small file fits inside the 1 MiB PagedPread read-ahead window (0-syscall hit).
            assert!(!view.will_slide_reload(4).unwrap());
        }

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_paged_pread_one_mib_sliding_window_and_pin_handoff() {
        let total_len = crate::config::DEFAULT_PREAD_WINDOW_BYTES + 16_384;
        let mut content = vec![0u8; total_len];
        for (i, b) in content.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let path = create_temp_test_file("view_pread_1mib_window.bin", &content);
        let cfg = crate::backing::BackingConfig {
            mode: crate::backing::BackingMode::PagedPread,
            ..Default::default()
        };
        let backing = crate::backing::FileBacking::open(&path, &cfg).unwrap();
        let mut view = BufferedFileView::from_backing(backing, 64, 0).unwrap();
        assert_eq!(view.active_bytes(), &content[0..64]);

        // Sliding within the 1 MiB window is a 0-syscall hit (will_slide_reload == false).
        assert!(!view.will_slide_reload(4096).unwrap());
        let cap_before = view.buffer_capacity();
        view.slide_view_to(4096).unwrap();
        assert_eq!(view.active_bytes(), &content[4096..4160]);
        assert_eq!(view.buffer_capacity(), cap_before);

        // Sliding past the 1 MiB window triggers a refill and serves exact disk bytes.
        let far_offset = (crate::config::DEFAULT_PREAD_WINDOW_BYTES + 4096) as u64;
        assert!(view.will_slide_reload((far_offset - 4096) as i64).unwrap());
        view.slide_view_to(far_offset).unwrap();
        assert_eq!(
            view.active_bytes(),
            &content[far_offset as usize..far_offset as usize + 64]
        );

        // Pin handoff via sync_viewport_from_slice resets window bounds cleanly;
        // sliding outside the pinned slice refills a fresh disk window.
        let synthetic_pin = vec![0xAAu8; 64];
        view.sync_viewport_from_slice(1024, &synthetic_pin);
        assert_eq!(view.active_bytes(), &synthetic_pin[..]);
        view.slide_view_to(2048).unwrap();
        assert_eq!(view.active_bytes(), &content[2048..2112]);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_buffered_file_view_mmap_truncation_auto_downgrades_on_slide() {
        let content = vec![b'Z'; 8192];
        let path = create_temp_test_file("view_mmap_trunc.bin", &content);
        let cfg = crate::backing::BackingConfig {
            mode: crate::backing::BackingMode::Mmap,
            ..Default::default()
        };
        let backing = crate::backing::FileBacking::open(&path, &cfg).unwrap();
        let mut view = BufferedFileView::from_backing(backing, 16, 0).unwrap();
        assert_eq!(view.backing_kind(), Some(crate::backing::BackingKind::Mmap));

        {
            let f = OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len(32).unwrap();
        }

        view.slide_view_to(4096).unwrap();
        assert_eq!(
            view.backing_kind(),
            Some(crate::backing::BackingKind::PagedPread)
        );
        assert_eq!(view.file_size().unwrap(), 32);
        assert_eq!(view.viewport_start_offset(), 16);
        assert_eq!(view.active_bytes(), &vec![b'Z'; 16][..]);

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
            bf.load_offset_absolute(0).unwrap();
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
            id: std::borrow::Cow::Borrowed("content"),
            header: std::borrow::Cow::Borrowed("Content"),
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
        assert!(hex.address_line_span_ranges.is_empty());
        assert!(hex.hex_line_span_ranges.is_empty());
        assert!(hex.str_line_span_ranges.is_empty());
    }

    #[test]
    fn test_new_worst_case_closures() {
        use crate::config::layout_consts::{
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
        assert_eq!(hex.id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        assert_eq!(hex.id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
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
        let _ = ViewTransformer::transform(&mut hex, bytes, 4, 100, 0, &[], None);
        assert_eq!(hex.visible_rows, 2);
        assert_eq!(hex.address_line_span_ranges.len(), 2);
        assert_eq!(hex.hex_line_span_ranges.len(), 2);
        assert_eq!(hex.str_line_span_ranges.len(), 2);

        for &(s, e) in &hex.address_line_span_ranges {
            assert!(e <= hex.address_span_descriptors.len());
            assert!(s <= e);
        }
        for &(s, e) in &hex.hex_line_span_ranges {
            assert!(e <= hex.hex_span_descriptors.len());
            assert!(s <= e);
        }
        for &(s, e) in &hex.str_line_span_ranges {
            assert!(e <= hex.str_span_descriptors.len());
            assert!(s <= e);
        }
    }

    #[test]
    fn test_transform_symbol_parity_ascii_and_control() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"a\nb\tc\rd e";
        let _ = ViewTransformer::transform(&mut hex, bytes, 16, 0, 0, &[], None);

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
        let _ = ViewTransformer::transform(&mut hex, bytes, 16, 0, 0, &[], None);

        let symbol_line = hex.get_pane_line(2, 0).unwrap();
        // Д is 2 bytes, 🌟 is 4 bytes.
        // Lead characters followed by continuation marks.
        assert!(symbol_line.contains(special_chars::CONTINUATION));
    }

    #[test]
    fn test_transform_zero_allocation_steady_state() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"abcdefghijklmnopqrstuvwxyz";
        let _ = ViewTransformer::transform(&mut hex, bytes, 4, 0, 0, &[], None);

        let cap_addr = hex.address_buffer.capacity();
        let cap_hex = hex.hex_buffer.capacity();
        let cap_str = hex.str_esc_buffer.capacity();
        let cap_agent = hex.agent_buffer.capacity();

        // transform again with smaller or equal size
        let _ = ViewTransformer::transform(&mut hex, b"hello world", 4, 0, 0, &[], None);

        assert_eq!(hex.address_buffer.capacity(), cap_addr);
        assert_eq!(hex.hex_buffer.capacity(), cap_hex);
        assert_eq!(hex.str_esc_buffer.capacity(), cap_str);
        assert_eq!(hex.agent_buffer.capacity(), cap_agent);
    }

    #[test]
    fn test_transform_cols_zero_guard() {
        let mut hex = HexSymbolTransformer::new();
        let _ = ViewTransformer::transform(&mut hex, b"hello", 0, 0, 0, &[], None);
        assert_eq!(hex.visible_rows, 0);
        assert!(hex.address_line_span_ranges.is_empty());
        assert!(hex.hex_line_span_ranges.is_empty());
        assert!(hex.str_line_span_ranges.is_empty());
    }

    #[test]
    fn test_transform_agent_toon_shape() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"hello world";
        let _ = ViewTransformer::transform(&mut hex, bytes, 4, 0, 0, &[], None);

        let rep = hex.get_agent_representation();
        assert!(rep.starts_with("start_offset: "));
        let decoded: serde_json::Value =
            toon_format::decode_default(rep).expect("valid TOON v4.4 hex viewport");
        let rows = decoded["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row.get("address").is_some());
            assert!(row.get("hex").is_some());
            assert!(row.get("symbol").is_some());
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
        let _ = ViewTransformer::transform(&mut hex, b"1234567890", 4, 0, 0, &[], None);
        assert_eq!(hex.line_count(), 3);
        assert_eq!(hex.address_line_span_ranges.len(), 3);
    }

    #[test]
    fn test_get_pane_line_valid() {
        let mut hex = HexSymbolTransformer::new();
        let bytes = b"12345678";
        let _ = ViewTransformer::transform(&mut hex, bytes, 4, 0, 0, &[], None);

        assert!(hex.get_pane_line(0, 0).is_some());
        assert!(hex.get_pane_line(1, 0).is_some());
        assert!(hex.get_pane_line(2, 0).is_some());

        let hex_line = hex.get_pane_line(1, 0).unwrap();
        assert_eq!(hex_line.len(), 12); // 4 bytes * 2 chars + spaces = 12 chars
    }

    #[test]
    fn test_get_pane_line_out_of_range() {
        let mut hex = HexSymbolTransformer::new();
        assert!(hex.get_pane_line(0, 0).is_none()); // empty

        let _ = ViewTransformer::transform(&mut hex, b"abc", 4, 0, 0, &[], None);
        assert!(hex.get_pane_line(3, 0).is_none()); // invalid pane
        assert!(hex.get_pane_line(0, 1).is_none()); // out of range row
    }

    #[test]
    fn test_agent_representation_prebuilt() {
        let mut hex = HexSymbolTransformer::new();
        assert_eq!(hex.get_agent_representation(), "");

        let _ = ViewTransformer::transform(&mut hex, b"abc", 4, 0, 0, &[], None);
        let rep = hex.get_agent_representation();
        assert!(rep.starts_with("start_offset: "));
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
        assert_eq!(plain.id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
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
        assert_eq!(plain.get_pane_line(0, 1), Some("·"));
        assert_eq!(plain.get_pane_line(0, 2), Some("·"));
    }

    #[test]
    fn test_plain_text_transformer_transform_utf8_boundary_safe() {
        let mut plain = PlainTextTransformer::new();
        // "Д" is 2 bytes (display width 1), "🌟" is 4 bytes (display width 2).
        // At wrap width 2, "Д" (1) + "🌟" (2) = 3 > 2 so they wrap cleanly across 3 lines.
        plain.transform("Д🌟a".as_bytes(), 2, 0);
        assert_eq!(plain.line_count(), 3);
        assert_eq!(plain.get_pane_line(1, 0), Some("Д"));
        assert_eq!(plain.get_pane_line(1, 1), Some("🌟"));
        assert_eq!(plain.get_pane_line(1, 2), Some("a"));

        // At wrap width 3, "Д🌟" fits exactly in 3 display columns, followed by "a".
        plain.transform("Д🌟a".as_bytes(), 3, 0);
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
        assert!(toon.starts_with("start_offset: "));
        let decoded: serde_json::Value =
            toon_format::decode_default(toon).expect("valid TOON v4.4 plaintext viewport");
        let rows = decoded["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["line"], "1");
        assert_eq!(rows[0]["content"], "hello");
        assert_eq!(rows[1]["line"], "2");
        assert_eq!(rows[1]["content"], "world");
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
    fn test_boxed_view_transformer_hex_symbol() {
        let mut tf: Box<dyn ViewTransformer + Send + Sync> = Box::new(HexSymbolTransformer::new());
        assert_eq!(tf.id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        assert_eq!(tf.panes().len(), 3);

        tf.transform(b"hello world!", 16, 0, 0, &[], None).unwrap();
        assert_eq!(tf.line_count(), 1);
        assert!(tf.get_pane_line(0, 0).is_some());
        assert!(tf.get_pane_line(1, 0).is_some());
        assert!(tf.get_pane_line(2, 0).is_some());
        assert_eq!(tf.get_pane_line(0, 1), None);
        assert!(tf.get_agent_representation().contains("address\thex\tsymbol"));
    }

    #[test]
    fn test_boxed_view_transformer_plain_text() {
        let mut tf: Box<dyn ViewTransformer + Send + Sync> = Box::new(PlainTextTransformer::new());
        assert_eq!(tf.id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
        assert_eq!(tf.panes().len(), 2);

        tf.transform(b"line 1\nline 2", 80, 0, 0, &[], None).unwrap();
        assert_eq!(tf.line_count(), 2);
        assert_eq!(tf.get_pane_line(0, 0), Some("1"));
        assert_eq!(tf.get_pane_line(1, 0), Some("line 1"));
        assert_eq!(tf.get_pane_line(0, 1), Some("2"));
        assert_eq!(tf.get_pane_line(1, 1), Some("line 2"));
        assert_eq!(tf.get_pane_line(0, 2), None);
        assert!(tf.get_agent_representation().contains("line\tcontent"));
    }

    #[test]
    fn test_exabyte_u64_offset_math_navigation() {
        let content = b"0123456789abcdef";
        let path = create_temp_test_file("hexing_test_exabyte.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 16);
        let mut view = BufferedFileView::new(bf, 16).unwrap();

        // Target offset exceeding i64::MAX (9.22 Exabytes)
        let exabyte_offset: u64 = 10_000_000_000_000_000_000;
        view.set_viewport_start(exabyte_offset).unwrap();

        // Should clamp to max_start (16 - 16 = 0) without wrapping into negative
        assert_eq!(view.viewport_start_offset(), 0);

        // Slide forward
        view.slide_view(8).unwrap();
        assert_eq!(view.viewport_start_offset(), 0); // clamped by file_len

        let _ = std::fs::remove_file(path);
    }
}
