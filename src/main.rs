#![allow(unknown_lints, dead_code, unused_mut, unused_variables)]
use clap::Parser;
use std::path::PathBuf;
use sysinfo::System;

use hexing_unit::engine::FileEngine;
use hexing_unit::ui;

use hexing_unit::config::{
    DEFAULT_FREE_MEM_PERCENTAGE, DEFAULT_THEME_PATH,
    FALLBACK_FREE_MEM_LIMIT, FALLBACK_TERMINAL_HEIGHT, FALLBACK_TERMINAL_WIDTH,
    MIN_SENSIBLE_BUFFER_SIZE,
};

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

    /// Run in Model Context Protocol (MCP) server mode over stdio JSON-RPC
    #[arg(short, long)]
    mcp: bool,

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
fn process_mcp_request(
    mcp_server: &mut hexing_unit::mcp::McpServer,
    req: serde_json::Value,
) -> Option<serde_json::Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(serde_json::json!({}));
    let id = req.get("id").cloned();

    let response = match method {
        "initialize" => {
            let requested_ver = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2024-11-05");
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": requested_ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "hexing_unit", "version": "0.1.0" }
                }
            })
        }
        "notifications/initialized" => {
            if id.is_none() {
                return None;
            }
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} })
        }
        "ping" => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => {
            let tools = hexing_unit::mcp::McpServer::tool_schemas();
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools } })
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = params.get("arguments").cloned().unwrap_or(serde_json::json!({}));
            match mcp_server.handle_tool_call(tool_name, arguments) {
                Ok(res) => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": res }),
                Err(e) => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32603, "message": e.to_string() }
                }),
            }
        }
        _ => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": "Method not found" }
        }),
    };
    Some(response)
}

fn run_mcp_server(
    file_path: Option<PathBuf>,
    capacity: usize,
    _config: hexing_unit::config::Config,
) -> std::io::Result<()> {
    use std::io::{BufRead, Write};
    let mut engine = FileEngine::new(std::env::temp_dir(), capacity);
    let target_path = file_path.or_else(|| {
        let p = PathBuf::from("assets/logo.png");
        if p.exists() { Some(p) } else { None }
    });
    if let Some(path) = target_path {
        let _ = engine.open_file(&path);
    }
    let plugin_manager = hexing_unit::plugin::PluginManager::new();
    let mut mcp_server = hexing_unit::mcp::McpServer::new(engine, plugin_manager);

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();

    for line in stdin.lock().lines().flatten() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) {
            if let Some(response) = process_mcp_request(&mut mcp_server, req) {
                let _ = writeln!(lock, "{}", response);
                let _ = lock.flush();
            }
        }
    }
    Ok(())
}

fn run_tui(
    file_path: PathBuf,
    capacity: usize,
    config: hexing_unit::config::Config,
) -> std::io::Result<()> {
    // Print loading message to standard output before initializing the TUI screen
    println!(
        "Loading '{}' into a {} memory buffer... Please wait.",
        file_path.display(),
        hexing_unit::buffered_file::size::format_size(capacity as u64)
    );
    use std::io::Write;
    std::io::stdout().flush()?;

    let mut engine = FileEngine::new(
        std::env::current_dir().unwrap_or_default(),
        capacity,
    );
    engine
        .open_file(&file_path)
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let terminal = ratatui::init();
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(FALLBACK_TERMINAL_WIDTH, FALLBACK_TERMINAL_HEIGHT));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::new(engine, config, initial_size);
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::other(e.to_string()));
    ratatui::restore();
    result
}

fn run_tui_welcome(config: hexing_unit::config::Config) -> std::io::Result<()> {
    let free_mem = get_free_system_memory().unwrap_or(FALLBACK_FREE_MEM_LIMIT);
    let target_size = (free_mem as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64;
    let capacity_bytes = std::cmp::max(MIN_SENSIBLE_BUFFER_SIZE, target_size) as usize;

    let engine = FileEngine::new(
        std::env::current_dir().unwrap_or_default(),
        capacity_bytes,
    );

    let terminal = ratatui::init();
    let size = terminal
        .size()
        .unwrap_or(ratatui::layout::Size::new(FALLBACK_TERMINAL_WIDTH, FALLBACK_TERMINAL_HEIGHT));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::new(engine, config, initial_size);
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::other(e.to_string()));
    ratatui::restore();
    result
}



fn main() -> std::io::Result<()> {
    let args = Args::parse();

    let mut config = hexing_unit::config::Config::load(DEFAULT_THEME_PATH).unwrap_or_default();
    if let Some(min_width) = args.picker_min_width {
        config.picker.min_preview_width = min_width;
    }
    if !args.picker_ignore.is_empty() {
        config.picker.ignore_patterns = args.picker_ignore.clone();
    }
    if args.no_gitignore {
        config.picker.use_gitignore = false;
    }
    if let Some(limit) = args.match_limit {
        config.picker.match_limit = limit;
    }
    if let Some(ref chunk_size_str) = args.search_chunk_size
        && let Some(bytes) = hexing_unit::buffered_file::size::parse_size(chunk_size_str)
    {
        config.picker.search_chunk_size = bytes as usize;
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
        // 3. Dispatch based on mode flag
        if args.mcp {
            run_mcp_server(Some(file_path), final_capacity, config)?;
        } else if args.cli {
            run_cli_stub(file_path, final_capacity)?;
        } else {
            run_tui(file_path, final_capacity, config)?;
        }
    } else if args.mcp {
        let default_capacity = (FALLBACK_FREE_MEM_LIMIT as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as usize;
        run_mcp_server(None, default_capacity, config)?;
    } else if args.cli {
        eprintln!("Error: CLI hex dump mode requires a file path argument.");
        std::process::exit(1);
    } else {
        run_tui_welcome(config)?;
    }

    Ok(())
}
