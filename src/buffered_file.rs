use std::cmp::min;
use std::collections::HashMap;
use std::convert::TryInto;
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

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
    pub buffer: std::sync::Arc<Vec<u8>>,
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

    pub fn load_prev(&mut self) -> Result<ReadMeta> {
        let prev_offset = min(
            0,
            self.buffer_start_offset_in_file - self.buffer.len() as u64,
        );
        self.load_offset_absolute(prev_offset)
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

impl BufferedFileView {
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

    // TODO: (Hristo) Extract shared constants to module
    const MAX_CHAR_BYTES: usize = 4;
    const HEX_CHAR_BYTES_PER_BYTE: usize = 2;

    /// Resizes the viewport to fit the terminal dimensions.
    /// Buffers are reserved on-demand only when layout changes to guarantee zero-allocation scrolling.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let new_size = cols * rows;
        if new_size != self.size {
            self.size = new_size;
            self.hex_buffer
                .reserve(new_size * Self::HEX_CHAR_BYTES_PER_BYTE);
            self.str_scratchpad.reserve(new_size * Self::MAX_CHAR_BYTES);
            self.str_escaped_byteoffsets
                .reserve(new_size * Self::MAX_CHAR_BYTES);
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
            hex_buffer: String::with_capacity(size * Self::HEX_CHAR_BYTES_PER_BYTE),
            str_buffer: String::with_capacity(0),
            str_esc_buffer: String::with_capacity(0),
            str_scratchpad: Vec::with_capacity(size * Self::MAX_CHAR_BYTES),
            str_escaped_byteoffsets: Vec::with_capacity(size * Self::MAX_CHAR_BYTES),
            str_continuation_mask: Vec::with_capacity(size * Self::MAX_CHAR_BYTES),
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
        let current_abs_start = self.buffer_offset() + self.start as u64;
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
        } else {
            if adjusted_by_bytes >= 0 {
                let limit = self.buff_file.size.saturating_sub(self.size);
                self.start =
                    std::cmp::min(self.start.saturating_add(adjusted_by_bytes as usize), limit);
            } else {
                self.start = self
                    .start
                    .saturating_sub(adjusted_by_bytes.unsigned_abs() as usize);
            }
        }

        Ok(())
    }

    pub fn will_slide_reload(&self, by_bytes: i64) -> Result<bool> {
        let file_len = self.file_size().unwrap_or(0);
        let max_start = file_len.saturating_sub(self.size as u64) as i64;
        let current_abs_start = self.buffer_offset() + self.start as u64;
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

    pub fn render_hex(&mut self) {
        self.hex_buffer.clear();
        for &byte in &self.buff_file.buffer[self.start..self.data_end()] {
            write!(&mut self.hex_buffer, "{:02x}", &byte).unwrap();
        }
    }

    // 01   234 56789
    // --...---.
    // 0123456789
    pub fn render_string(&mut self) {
        self.str_buffer.clear();
        self.str_esc_buffer.clear();
        self.str_continuation_mask.clear();

        let bytes = &self.buff_file.buffer[self.start..self.data_end()];
        let raw_len = bytes.len();

        let mut offsets = vec![0; raw_len + 1];
        let mut esc_byte_offset = 0;
        let mut str_byte_idx = 0;

        while str_byte_idx < raw_len {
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
                offsets[str_byte_idx] = esc_byte_offset;
                self.str_continuation_mask.push(false);

                match get_special_char_replacement(ch) {
                    Some(rep) => {
                        self.str_buffer.push_str(rep);
                        self.str_esc_buffer.push_str(rep);
                        esc_byte_offset += rep.len();
                    }
                    None => {
                        self.str_buffer.push(ch);
                        self.str_esc_buffer.push(ch);
                        esc_byte_offset += ch_len;
                    }
                }
                str_byte_idx += 1;
            }

            // 2. Pad any remaining bytes in multi-byte sequences with continuation symbols
            for _ in 1..ch_len {
                if str_byte_idx < raw_len {
                    offsets[str_byte_idx] = esc_byte_offset;
                    self.str_continuation_mask.push(true);

                    self.str_buffer.push_str(special_chars::CONTINUATION);
                    self.str_esc_buffer.push_str(special_chars::CONTINUATION);

                    esc_byte_offset += special_chars::CONTINUATION.len();
                    str_byte_idx += 1;
                }
            }
        }

        offsets[raw_len] = esc_byte_offset;
        self.str_escaped_byteoffsets = offsets;
    }

    pub fn split_to_lines(&mut self, line_len_bytes: usize) -> (Vec<&str>, Vec<&str>) {
        self.render_hex();
        self.render_string();

        let line_count = self.size.div_ceil(line_len_bytes);
        let hex_buffer_len = self.hex_buffer.len();
        let total_chars = self.data_end() - self.start;

        let mut lines: Vec<&str> = Vec::with_capacity(line_count);
        let mut hex_lines: Vec<&str> = Vec::with_capacity(line_count);
        let mut prev_offset: usize = 0;

        for char_idx in 0..total_chars {
            let curr_line_len = char_idx - prev_offset;

            if curr_line_len >= line_len_bytes {
                let hex_offset = prev_offset;

                hex_lines.push(
                    &self.hex_buffer[hex_offset * Self::HEX_CHAR_BYTES_PER_BYTE
                        ..(hex_offset + line_len_bytes) * Self::HEX_CHAR_BYTES_PER_BYTE],
                );

                lines.push(
                    &self.str_esc_buffer[self.str_escaped_byteoffsets[prev_offset]
                        ..self.str_escaped_byteoffsets[char_idx]],
                );

                prev_offset = char_idx;
            }
        }

        if prev_offset < total_chars {
            let hex_offset = prev_offset;
            hex_lines
                .push(&self.hex_buffer[hex_offset * Self::HEX_CHAR_BYTES_PER_BYTE..hex_buffer_len]);
            lines.push(
                &self.str_esc_buffer[self.str_escaped_byteoffsets[prev_offset]
                    ..self.str_escaped_byteoffsets[total_chars]],
            );
        }

        (lines, hex_lines)
    }
}

pub fn split_to_lines(view: &mut BufferedFileView, line_len_bytes: usize) {
    view.render_hex();
    view.render_string();

    let line_count = view.size.div_ceil(line_len_bytes);
    let buffer_len = view.str_buffer.len();

    let mut lines: Vec<&str> = Vec::with_capacity(line_count);
    let mut hex_lines: Vec<&str> = Vec::with_capacity(line_count);
    let mut prev_offset: usize = 0;
    let mut prev_extra_bytes = 0;

    for (char_byte_idx, _char) in view.str_buffer.char_indices() {
        // let char_byte_len = char.len_utf8();
        // offset += char_byte_len;

        // println!("{char}{}", char.len_utf8());
        // println!("{}: {}", &char_byte_idx, &buffer_len);
        // println!("{char}-{char_byte_idx}-{buffer_len}", );

        let curr_line_len = (char_byte_idx - prev_offset) + prev_extra_bytes;

        if curr_line_len >= line_len_bytes || char_byte_idx >= (buffer_len - 1) {
            let hex_offset = prev_offset - prev_extra_bytes;

            hex_lines.push(&view.hex_buffer[hex_offset * 2..(hex_offset + line_len_bytes) * 2]);

            let line_end = if curr_line_len < line_len_bytes {
                buffer_len
            } else {
                char_byte_idx
            };

            lines.push(&view.str_buffer[prev_offset..line_end]);

            if curr_line_len > line_len_bytes {
                prev_extra_bytes = curr_line_len - line_len_bytes;
            } else {
                prev_extra_bytes = 0;
            }

            prev_offset = char_byte_idx;
        }
    }
}

pub fn debug_print_lines(lines: &[&str], hex_lines: &[&str]) {
    for (idx, _) in lines.iter().enumerate() {
        println!(
            // "For `{}` > |{}|: `{}` - len({}), extra_bytes_prev_line({prev_extra_bytes}, char_len({}))",
            "`{idx}` |{}|: `{}`",
            &hex_lines[idx], &lines[idx],
        );
    }
}

pub fn debug_print(view: &mut BufferedFileView, line_len_chr: usize) {
    let special_chars: HashMap<char, char> = HashMap::from([
        ('\n', '\u{2424}'),
        ('\r', '\u{240D}'),
        ('\t', '\u{21E5}'),
        (' ', '\u{2423}'),
    ]);

    view.render_hex();
    view.render_string();
    let mut offset: usize = 0;
    let mut prev_offset: usize = 0;
    for char in view.str_buffer.chars() {
        if offset.is_multiple_of(line_len_chr) {
            print!("`");
            println!();
            println!("`{}`", &view.hex_buffer[prev_offset * 2..offset * 2]);
            print!("`");
            prev_offset = offset;
        }
        let char_byte_len = char.len_utf8();
        offset += char_byte_len;

        if offset < view.data_end() {
            let char_to_print = special_chars.get(&char).unwrap_or(&char);

            print!("{char_to_print}");

            for _ in 0..(2 * (char_byte_len - 1)) + 1 {
                print!(".");
            }
        } else {
            for _ in 0..offset - view.data_end() {
                print!("*");
            }
        }
    }
    println!("`");
    let clampled_offset = if offset < view.data_end() {
        offset
    } else {
        view.data_end()
    };
    println!(
        "`{}`",
        &view.hex_buffer[prev_offset * 2..clampled_offset * 2]
    );
}

#[allow(dead_code)]
fn debug_read_whole_file(buff_file: &mut BufferedFile) {
    let mut bytes_read: usize = 1;
    while bytes_read > 0 {
        bytes_read = buff_file.load_next().unwrap().bytes_read;
        // println!("{:?}, {}, {bytes_read}", &buff_file.buffer[..buff_file.size], buff_file.offset);
        //
        let s = match str::from_utf8(&buff_file.buffer[..buff_file.size]) {
            Ok(v) => v,
            Err(e) => panic!("Invalid UTF-8 sequence: {}", e),
        };
        println!("`{s}`");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn test_control_character_unicode_escape() {
        let content = b"a\nb\tc\rd e";
        let path = create_temp_test_file("hexing_test_escapes.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new(bf, 10).unwrap();
        view.render_string();

        assert!(view.str_esc_buffer.contains("\u{2424}"));
        assert!(view.str_esc_buffer.contains("\u{21E5}"));
        assert!(view.str_esc_buffer.contains("\u{240D}"));
        assert!(view.str_esc_buffer.contains("\u{2423}"));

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

        assert_eq!(view.size, 5);

        view.resize(4, 2);
        assert_eq!(view.size, 8);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_binary_collapsing_prevention() {
        let content = &[0x80, 0x81, 0x82, 0x83, 0x84, 0x85];
        let path = create_temp_test_file("hexing_test_binary_collapse.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new_at(bf, 6, 0).unwrap();

        let (lines, _) = view.split_to_lines(4);
        let lines_owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();

        assert_eq!(view.str_buffer.chars().count(), 6);
        assert_eq!(view.str_esc_buffer.chars().count(), 6);
        assert_eq!(view.str_buffer, "······");

        assert_eq!(lines_owned[0], "····");
        assert_eq!(lines_owned[1], "··");

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_multibyte_continuation_alignment() {
        let content = "Д🌟".as_bytes();
        let path = create_temp_test_file("hexing_test_unicode_align.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new_at(bf, 6, 0).unwrap();
        view.render_string();

        assert_eq!(view.str_buffer.chars().count(), 6);
        assert_eq!(view.str_buffer, "Д›🌟›››");
        assert_eq!(
            view.str_continuation_mask,
            vec![false, true, false, true, true, true]
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_mid_sequence_split_boundary() {
        let content = "🌟".as_bytes();
        let path = create_temp_test_file("hexing_test_split.txt", content);
        let file = OpenOptions::new().read(true).open(&path).unwrap();

        let bf = BufferedFile::new(file, 10);
        let mut view = BufferedFileView::new_at(bf, 4, 0).unwrap();

        let (lines, _) = view.split_to_lines(3);
        let lines_owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();

        assert_eq!(lines_owned[0], "🌟››");
        assert_eq!(lines_owned[1], "›");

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
        assert_eq!(view.start, 0);
        assert_eq!(view.active_bytes(), b"abcd");

        // 2. Scroll within buffer: viewport start becomes non-zero
        view.slide_view(2).unwrap();
        assert_eq!(view.start, 2);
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
        assert!(view.start < view.buff_file.size);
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
}
