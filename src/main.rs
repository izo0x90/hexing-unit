#![allow(dead_code, unused_mut, unused_variables)]
use clap::Parser;
use std::fs::OpenOptions;
use std::path::PathBuf;
use sysinfo::System;

use hexing_unit::buffered_file::{BufferedFile, BufferedFileView};
use hexing_unit::ui;

// Memory buffer allocation defaults
const DEFAULT_FREE_MEM_PERCENTAGE: f64 = 0.50; // Allocates up to 50% of available free RAM
const FALLBACK_FREE_MEM_LIMIT: u64 = 256 * hexing_unit::buffered_file::size::MB; // 256 MB fallback if system query fails
const MIN_SENSIBLE_BUFFER_SIZE: u64 = 1 * hexing_unit::buffered_file::size::MB; // 1 MB buffer floor for constrained environments

// Viewport layout defaults
const DEFAULT_LINE_LEN: usize = 140; // Number of columns for hex parsing

#[derive(Parser, Debug)]
#[command(name = "hexing_unit")]
#[command(about = "A hyper-efficient hex and content viewer for giant files.", long_about = None)]
struct Args {
    /// Path to the file to open
    #[arg(value_name = "FILE")]
    file_path: Option<PathBuf>,

    /// Set a custom buffer capacity (e.g., "512MB", "10KB", or raw bytes "104857600")
    #[arg(short, long, value_name = "SIZE")]
    buffer_size: Option<String>,

    /// Run in standard CLI output/hex dump mode instead of starting the TUI
    #[arg(short, long)]
    cli: bool,

    /// Minimum width of the preview pane in the fuzzy file picker
    #[arg(long, value_name = "WIDTH")]
    picker_min_width: Option<u16>,

    /// Patterns to ignore during file search
    #[arg(long, value_name = "PATTERNS", value_delimiter = ',')]
    picker_ignore: Vec<String>,

    /// Disable use of .gitignore files
    #[arg(long)]
    no_gitignore: bool,

    /// Maximum number of search matches to load
    #[arg(long, value_name = "LIMIT")]
    match_limit: Option<usize>,

    /// Chunk size for search threads (e.g., "100MB", "10KB", or raw bytes)
    #[arg(long, value_name = "SIZE")]
    search_chunk_size: Option<String>,
}

/// Robust, cross-platform query for free system memory.
fn get_free_system_memory() -> Option<u64> {
    let mut sys = System::new();
    sys.refresh_memory();
    Some(sys.available_memory()) // Returns bytes in sysinfo v0.31
}

fn run_cli_stub(file_path: PathBuf, capacity: usize) -> std::io::Result<()> {
    println!("Entering CLI hex dump mode for: {}", file_path.display());
    println!("Allocated buffer capacity: {} bytes", capacity);
    // TODO: Implement streaming CLI hex dump here
    Ok(())
}

fn run_tui(
    file_path: PathBuf,
    capacity: usize,
    picker_config: hexing_unit::config::PickerConfig,
) -> std::io::Result<()> {
    // Print loading message to standard output before initializing the TUI screen
    println!(
        "Loading '{}' into a {} memory buffer... Please wait.",
        file_path.display(),
        hexing_unit::buffered_file::size::format_size(capacity as u64)
    );
    use std::io::Write;
    std::io::stdout().flush()?;

    let file = OpenOptions::new().read(true).open(&file_path)?;
    let buff_file = BufferedFile::new(file, capacity);
    let buff_view = BufferedFileView::new(buff_file, DEFAULT_LINE_LEN)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;

    let terminal = ratatui::init();
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(80, 24));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::new(
        Some(buff_view),
        Some(file_path),
        picker_config,
        capacity,
        initial_size,
    );
    if let Err(e) = app.load_theme("./assets/shades_of_purple.vim") {
        ratatui::restore();
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            e.to_string(),
        ));
    }
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
    ratatui::restore();
    result
}

fn run_tui_welcome(picker_config: hexing_unit::config::PickerConfig) -> std::io::Result<()> {
    let terminal = ratatui::init();
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(80, 24));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let free_mem = get_free_system_memory().unwrap_or(FALLBACK_FREE_MEM_LIMIT);
    let target_size = (free_mem as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64;
    let capacity_bytes = std::cmp::max(MIN_SENSIBLE_BUFFER_SIZE, target_size) as usize;
    let mut app = ui::UIApp::new(None, None, picker_config, capacity_bytes, initial_size);
    if let Err(e) = app.load_theme("./assets/shades_of_purple.vim") {
        ratatui::restore();
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            e.to_string(),
        ));
    }
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
    ratatui::restore();
    result
}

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

fn ui_test() -> std::io::Result<()> {
    let terminal = ratatui::init();
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(80, 24));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    const DEBUG_LINE_LEN: usize = 140;
    let file_path = std::path::PathBuf::from("test_data/text3.txt");
    let file = OpenOptions::new().read(true).open(&file_path).unwrap();
    let mut buff_file = BufferedFile::new(file, DEBUG_LINE_LEN * 10);
    let mut buff_view = BufferedFileView::new(buff_file, DEBUG_LINE_LEN).unwrap();
    let mut app = ui::UIApp::new(
        Some(buff_view),
        Some(file_path),
        hexing_unit::config::PickerConfig::default(),
        DEBUG_LINE_LEN * 10,
        initial_size,
    );
    if let Err(e) = app.load_theme("./assets/shades_of_purple.vim") {
        ratatui::restore();
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            e.to_string(),
        ));
    }
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
    ratatui::restore();
    result?;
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

fn main() -> std::io::Result<()> {
    let args = Args::parse();

    let mut picker_config = hexing_unit::config::PickerConfig::default();
    if let Some(min_width) = args.picker_min_width {
        picker_config.min_preview_width = min_width;
    }
    if !args.picker_ignore.is_empty() {
        picker_config.ignore_patterns = args.picker_ignore.clone();
    }
    if args.no_gitignore {
        picker_config.use_gitignore = false;
    }
    if let Some(limit) = args.match_limit {
        picker_config.match_limit = limit;
    }
    if let Some(ref chunk_size_str) = args.search_chunk_size {
        if let Some(bytes) = hexing_unit::buffered_file::size::parse_size(chunk_size_str) {
            picker_config.search_chunk_size = bytes as usize;
        }
    }

    if let Some(file_path) = args.file_path {
        // 1. Validate file exists and read its size
        let file_metadata = std::fs::metadata(&file_path)?;
        let file_len = file_metadata.len();

        // 2. Resolve target buffer capacity
        let capacity_bytes = if let Some(ref custom_size) = args.buffer_size {
            hexing_unit::buffered_file::size::parse_size(custom_size)
                .unwrap_or(FALLBACK_FREE_MEM_LIMIT)
        } else {
            let free_mem = get_free_system_memory().unwrap_or(FALLBACK_FREE_MEM_LIMIT);
            let target_size = (free_mem as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64;
            std::cmp::max(MIN_SENSIBLE_BUFFER_SIZE, target_size)
        };

        // Use the smaller of: resolved capacity or the entire file size
        let final_capacity = std::cmp::min(file_len, capacity_bytes) as usize;

        // 3. Dispatch based on CLI flag
        if args.cli {
            run_cli_stub(file_path, final_capacity)?;
        } else {
            run_tui(file_path, final_capacity, picker_config)?;
        }
    } else {
        if args.cli {
            eprintln!("Error: CLI hex dump mode requires a file path argument.");
            std::process::exit(1);
        } else {
            run_tui_welcome(picker_config)?;
        }
    }

    Ok(())
}
