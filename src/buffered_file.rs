use std::cmp::min;
use std::collections::HashMap;
use std::fmt::Write;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};

use crate::{Error, Result};

#[derive(Debug)]
pub struct BufferedFile {
    file: File,
    offset: u64,
    size: usize,
    buffer: Vec<u8>,
}

impl BufferedFile {
    pub fn new(file: File, capacity: usize) -> BufferedFile {
        BufferedFile {
            file,
            offset: 0,
            size: 0,
            buffer: vec![0; capacity],
        }
    }

    fn load_next(&mut self) -> Result<usize> {
        let bytesread = self.file.read(&mut self.buffer);
        match bytesread {
            Ok(bytesread) => {
                self.size = bytesread;
                self.offset += bytesread as u64;
                Ok(bytesread)
            }
            Err(io_e) => Err(Error::FileReadFailed(io_e)),
        }
    }

    fn load_at(&mut self, offset: u64) -> Result<usize> {
        match self.file.seek(SeekFrom::Start(offset)) {
            Ok(_) => Ok(self.load_next()?),
            Err(io_e) => Err(Error::FileReadFailed(io_e)),
        }
    }

    fn load_prev(&mut self) -> Result<usize> {
        let prev_offset = min(0, self.offset - self.buffer.len() as u64);
        Ok(self.load_at(prev_offset)?)
    }
}

pub struct BufferedFileView {
    buff_file: BufferedFile,
    start: usize,
    size: usize,
    pub hex_buffer: String,
    pub str_buffer: String,
}

impl BufferedFileView {
    const HEX_CHAR_BYTES_PER_BYTE: usize = 2;

    pub fn new(buff_file: BufferedFile, size: usize) -> BufferedFileView {
        BufferedFileView {
            buff_file,
            start: 0,
            size,
            hex_buffer: String::with_capacity(size * Self::HEX_CHAR_BYTES_PER_BYTE),
            str_buffer: String::with_capacity(0),
        }
    }

    pub fn init(&mut self) {
        // TODO: FIX
        self.buff_file.load_next().unwrap();
    }

    // pub fn init_at(&mut self, at: u64) {
    //     self.buff_file.load_at(load_at);
    // }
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

    pub fn render_hex(&mut self) {
        self.hex_buffer.clear();
        for &byte in &self.buff_file.buffer[self.start..self.data_end()] {
            write!(&mut self.hex_buffer, "{:02x}", &byte).unwrap();
        }
    }

    pub fn render_string(&mut self) {
        self.str_buffer =
            String::from_utf8_lossy(&self.buff_file.buffer[self.start..self.start + self.size])
                .into_owned();
        println!("len:{}", &self.str_buffer.len());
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
    let mut bytesread: usize = 1;
    while bytesread > 0 {
        bytesread = buff_file.load_next().unwrap();
        // println!("{:?}, {}, {bytesread}", &buff_file.buffer[..buff_file.size], buff_file.offset);
        //
        let s = match str::from_utf8(&buff_file.buffer[..buff_file.size]) {
            Ok(v) => v,
            Err(e) => panic!("Invalid UTF-8 sequence: {}", e),
        };
        println!("`{s}`");
    }
}
