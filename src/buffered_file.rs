use std::cmp::min;
use std::collections::HashMap;
use std::convert::TryInto;
use std::fmt::Write;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::{Error, Result};

// TODO: (Hristo) Figure out what actually needs to be pub for this to be used as stand alone crate

#[derive(Debug)]
pub struct BufferedFile {
    file: File,
    has_data: bool,
    buffer_start_offset_in_file: u64,
    size: usize,
    pub buffer: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct ReadMeta {
    bytes_read: usize,
    buff_offset: usize,
}

impl BufferedFile {
    pub fn new(file: File, capacity: usize) -> BufferedFile {
        BufferedFile {
            file,
            has_data: false,
            buffer_start_offset_in_file: 0,
            size: 0,
            buffer: vec![0; capacity],
        }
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

        self.buffer.copy_within(overlap_range, dest_usize);

        Ok(())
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
            return Err(Error::DebugBuffRangeErr);
        } // Noop on whole file in mem

        // TODO: (Hristo) review these paths - END

        let file_len = self.file.metadata()?.len();
        let buff_absolute_start = self.buffer_start_offset_in_file;
        let buff_absolute_end = buff_absolute_start + buffer_capacity;
        let absolute_offset_start = min(
            offset.saturating_sub(b_view_size),
            file_len - buffer_capacity,
        );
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

        let new_data_range = &mut self.buffer[new_data_start..new_data_end];

        let mut bytes_read: usize = 0;
        if !new_data_range.is_empty() {
            self.file.seek(SeekFrom::Start(offset_in_file))?;
            bytes_read = self.file.read(new_data_range)?;
        }

        let overlap_size_usize: usize = overlap_size.try_into()?;
        let new_size = bytes_read + overlap_size_usize;
        let new_buffer_start_offset_in_file = absolute_offset_start;

        self.update_after_read(new_size, new_buffer_start_offset_in_file);

        if cfg!(debug_assertions) {
            let doble_check_new_offset_in_file = if bytes_read > 0 {
                (self.file.stream_position()? + overlap_size) - buffer_capacity
            } else {
                self.file.stream_position()? - buffer_capacity
            };
            debug_assert!(doble_check_new_offset_in_file == absolute_offset_start);
            debug_assert!(self.size == self.buffer.capacity());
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
        let bytes_read = self.file.read(&mut self.buffer)?;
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

fn get_special_char_replacement(chr_byte: u8) -> Option<&'static [u8]> {
    match chr_byte {
        b'\n' => Some("\u{2424}".as_bytes()),
        b'\r' => Some("\u{240D}".as_bytes()),
        b'\t' => Some("\u{21E5}".as_bytes()),
        b' ' => Some("\u{2423}".as_bytes()),
        _ => None,
    }
}

pub struct BufferedFileView {
    pub buff_file: BufferedFile,
    start: usize,
    size: usize,
    pub hex_buffer: String,
    pub str_buffer: String,
    pub str_esc_buffer: String,
    str_scratchpad: Vec<u8>,
    str_escaped_byteoffsets: Vec<usize>,
}

impl BufferedFileView {
    // TODO: (Hristo) Extract shared constants to module
    const MAX_CHAR_BYTES: usize = 4;
    const HEX_CHAR_BYTES_PER_BYTE: usize = 2;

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
        })
    }

    #[inline]
    fn data_end(&self) -> usize {
        let total_file_buff_end = self.start + self.buff_file.size;
        let full_view_end = self.start + self.size;

        if full_view_end > total_file_buff_end {
            total_file_buff_end
        } else {
            full_view_end
        }
    }

    pub fn slide_view(&mut self, by_bytes: i64) -> Result<()> {
        let new_start_of_view = self.start as i64 + by_bytes;
        let view_buff_size_i64 = self.size as i64;
        let new_end_of_view = by_bytes + view_buff_size_i64;
        let file_buff_size_i64 = self.buff_file.size as i64;

        // TODO: (Hristo) Fix this logic
        if ((new_start_of_view < 0 && !self.buff_file.is_at_top()?)
            || (new_end_of_view > file_buff_size_i64 && !self.buff_file.is_at_bottom()?))
            && !self.buff_file.is_fully_loaded()?
        {
            let read_meta = self.buff_file.load_offset_from_current(by_bytes).unwrap();
            self.start = read_meta.buff_offset;
        } else {
            let by_bytes_usize: usize = by_bytes.try_into().unwrap();
            self.start += by_bytes_usize;
        }

        Ok(())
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
        self.str_scratchpad.clear();
        self.str_escaped_byteoffsets.clear();
        let mut total_shift = 0;
        for (idx, byte) in self.buff_file.buffer[self.start..self.start + self.size]
            .iter()
            .enumerate()
        {
            self.str_escaped_byteoffsets.push(idx + total_shift);
            match get_special_char_replacement(*byte) {
                Some(bytes) => {
                    self.str_scratchpad.extend(bytes);
                    total_shift += bytes.len() - 1;
                }
                None => self.str_scratchpad.push(*byte),
            };
        }
        self.str_escaped_byteoffsets.push(self.str_scratchpad.len());
        self.str_buffer =
            String::from_utf8_lossy(&self.buff_file.buffer[self.start..self.start + self.size])
                .into_owned();
        self.str_esc_buffer = String::from_utf8_lossy(&self.str_scratchpad).into_owned();
        println!("len:{}", &self.str_buffer.len());
    }

    pub fn split_to_lines(&mut self, line_len_bytes: usize) -> (Vec<&str>, Vec<&str>) {
        self.render_hex();
        self.render_string();

        let line_count = self.size.div_ceil(line_len_bytes);
        let buffer_len = self.str_buffer.len();
        let hex_buffer_len = self.hex_buffer.len();

        let mut lines: Vec<&str> = Vec::with_capacity(line_count);
        let mut hex_lines: Vec<&str> = Vec::with_capacity(line_count);
        let mut prev_offset: usize = 0;
        let mut line_idx = 0;
        let mut prev_extra_bytes = 0;

        // if cfg!(debug_assertions) {
        //     println!("{}", &self.str_buffer);
        //     println!("{}", &self.str_esc_buffer);
        // }

        // TODO: (Hristo) Pad fill char for bytes that get "compressed" by multibyte unicode chars
        for (char_byte_idx, char) in self.str_buffer.char_indices() {
            let curr_line_len = (char_byte_idx - prev_offset) + prev_extra_bytes;

            if curr_line_len >= line_len_bytes || char_byte_idx >= (buffer_len - 1) {
                let hex_offset = prev_offset - prev_extra_bytes;

                // println!("{hex_offset} {} {} {}", self.hex_buffer.len(), buffer_len, char_byte_idx);
                hex_lines.push(
                    &self.hex_buffer[hex_offset * Self::HEX_CHAR_BYTES_PER_BYTE
                        ..min(
                            hex_buffer_len,
                            ((hex_offset + line_len_bytes) * Self::HEX_CHAR_BYTES_PER_BYTE),
                        )],
                );

                let line_end = if curr_line_len < line_len_bytes {
                    buffer_len
                } else {
                    char_byte_idx
                };

                // lines.push(&self.str_buffer[prev_offset..line_end]);
                lines.push(
                    &self.str_esc_buffer[self.str_escaped_byteoffsets[prev_offset]
                        ..self.str_escaped_byteoffsets[line_end]],
                );

                if curr_line_len > line_len_bytes {
                    prev_extra_bytes = curr_line_len - line_len_bytes;
                } else {
                    prev_extra_bytes = 0;
                }

                // if cfg!(debug_assertions) {
                //     println!(
                //         // "For `{}` > |{}|: `{}` - len({}), extra_bytes_prev_line({prev_extra_bytes}, char_len({}))",
                //         "`{line_idx}` |{}|: `{}` - len({}), extra_bytes_prev_line({prev_extra_bytes}, char_len({}))",
                //         &hex_lines[line_idx],
                //         &lines[line_idx],
                //         &curr_line_len,
                //         curr_line_len - prev_extra_bytes
                //     );
                // }

                line_idx += 1;
                prev_offset = char_byte_idx;
            }
        }

        (lines, hex_lines)
    }
}

pub fn split_to_lines(view: &mut BufferedFileView, line_len_bytes: usize) {
    let special_chars: HashMap<char, char> = HashMap::from([
        ('\n', '\u{2424}'),
        ('\r', '\u{240D}'),
        ('\t', '\u{21E5}'),
        (' ', '\u{2423}'),
    ]);

    view.render_hex();
    view.render_string();

    let line_count = view.size.div_ceil(line_len_bytes);
    let buffer_len = view.str_buffer.len();

    let mut lines: Vec<&str> = Vec::with_capacity(line_count);
    let mut hex_lines: Vec<&str> = Vec::with_capacity(line_count);
    let mut prev_offset: usize = 0;
    let mut line_idx = 0;
    let mut prev_extra_bytes = 0;

    println!("{}", &view.str_buffer);

    for (char_byte_idx, char) in view.str_buffer.char_indices() {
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

            println!(
                "For `{char}` > `{}`: |{}| - len({}), extra({prev_extra_bytes}, char_len({}))",
                &lines[line_idx],
                &hex_lines[line_idx],
                &curr_line_len,
                curr_line_len - prev_extra_bytes
            );

            line_idx += 1;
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

    #[test]
    fn adds_two_plus_two() {
        let file = OpenOptions::new()
            .read(true)
            .open("test_data/text4.txt")
            .unwrap();
        let mut buff_file = BufferedFile::new(file, 10);
        buff_file.load_offset_from_current(0).unwrap();
        buff_file.load_offset_from_current(-11).unwrap();
        // buff_file.load_offset_from_current(2).unwrap();
        buff_file.load_offset_from_current(10).unwrap();

        assert_eq!(add_two(2), 4);
    }
}
