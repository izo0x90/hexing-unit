use std::fs::OpenOptions;
use std::io::Result;

use hexing_unit::buffered_file::{self, BufferedFile, BufferedFileView};
use hexing_unit::ui;

fn utf_tst() {
    // let buf = &[0x41u8, 0x41u8, 0x42u8];
    let buf = &[0x41u8, 0x41u8, 0x42u8, 0xF0u8, 0x9Fu8, 0x98u8, 0x83u8];
    // let buf = &[0x41u8, 0x41u8, 0x42u8, 0xF0u8, 0x9Fu8, 0x98u8];
    // let buf = &[0x41u8, 0x41u8, 0x42u8, 0x01u8, 0xf6u8, 0x00u8];

    // let s_lossy = String::from_utf8_lossy(&buf[..6]);
    let s_lossy = String::from_utf8_lossy(buf);
    println!("result: {}", s_lossy);

    let s = match str::from_utf8(buf) {
        Ok(v) => v,
        Err(e) => panic!("Invalid UTF-8 sequence: {}", e),
    };

    println!("result: {}", s);

    println!("{:p}-{:p}", s, s_lossy.as_ptr());
}

fn ui_test() -> Result<()> {
    let terminal = ratatui::init();
    const DEBUG_LINE_LEN: usize = 140;
    let file_path = std::path::PathBuf::from("test_data/text3.txt");
    let file = OpenOptions::new().read(true).open(&file_path).unwrap();
    let mut buff_file = BufferedFile::new(file, DEBUG_LINE_LEN * 10);
    let mut buff_view = BufferedFileView::new(buff_file, DEBUG_LINE_LEN).unwrap();
    let result = ui::UIApp::new(buff_view, file_path)
        .load_theme("./assets/shades_of_purple.vim")?
        .run(terminal);
    ratatui::restore();
    Ok(())
}

fn read_test() {
    let file = OpenOptions::new()
        .read(true)
        .open("test_data/text4.txt")
        .unwrap();
    let mut buff_file = BufferedFile::new(file, 10);
    // buff_file.load_offset_from_current(0).unwrap();
    // buff_file.load_offset_from_current(-11).unwrap();
    // buff_file.load_offset_from_current(2).unwrap();
    // buff_file.load_offset_from_current(10).unwrap();
    // buff_file.load_next();
    // buff_file.load_offset_from_current(13).unwrap();
    // buff_file.load_offset_absolute(0).unwrap();
    buff_file.load_offset_absolute(300).unwrap();
    println!(
        "----------------------------------------------------------------------------------------------------"
    );
    buff_file.load_offset_from_current(-1).unwrap();
}

fn view_test() {
    const DEBUG_LINE_LEN: usize = 140;
    let file = OpenOptions::new()
        .read(true)
        .open("test_data/text3.txt")
        .unwrap();
    let mut buff_file = BufferedFile::new(file, DEBUG_LINE_LEN * 10);
    let mut buff_view = BufferedFileView::new(buff_file, DEBUG_LINE_LEN).unwrap();
    // buff_view.slide_view(DEBUG_LINE_LEN as i64);
    // let (lines, hex_lines) = buff_view.split_to_lines(DEBUG_LINE_LEN / 10);
    let (lines, hex_lines) = buff_view.split_to_lines(108);
    println!(
        "----------------------------------------------------------------------------------------------------"
    );
    println!("{:?}", lines);
    println!(
        "----------------------------------------------------------------------------------------------------"
    );
    hexing_unit::buffered_file::debug_print_lines(&lines, &hex_lines);
    println!(
        "----------------------------------------------------------------------------------------------------"
    );
    println!("{}", String::from_utf8_lossy(&buff_view.buff_file.buffer));

    // println!("DEC: {}, HEX: {:02x}", buff_file.buffer[0], buff_file.buffer[0]);
    // println!("Prev: {} {}", buff_file.load_prev(), 50_u64);
    // println!("DEC: {}, HEX: {:02x}", buff_file.buffer[0], buff_file.buffer[0]);
    // buff_view.render_hex(&buff_file);
    // println!("HEX Str: {}", &buff_view.hex_buffer);
}

fn main() -> Result<()> {
    // utf_tst();
    // read_test();
    // view_test();
    ui_test();

    Ok(())
}
