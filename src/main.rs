use clap::Parser;
use std::path::{Component, Path, PathBuf};

use hexing_unit::backing::{BackingConfig, BackingMode};
use hexing_unit::engine::FileEngine;
use hexing_unit::ui;

use hexing_unit::config::{
    DEFAULT_FREE_MEM_PERCENTAGE, DEFAULT_HEAP_SNAPSHOT_THRESHOLD, DEFAULT_MAX_MEMORY_FALLBACK,
    DEFAULT_THEME_PATH, FALLBACK_FREE_MEM_LIMIT, FALLBACK_TERMINAL_HEIGHT, FALLBACK_TERMINAL_WIDTH,
    MIN_SENSIBLE_BUFFER_SIZE,
};

#[derive(Parser, Debug)]
#[command(name = "hexing_unit")]
#[command(about = "A hyper-efficient hex and content viewer for giant files.", long_about = None)]
struct Args {
    /// Path to the file to open
    #[arg(value_name = "FILE")]
    file_path: Option<PathBuf>,

    /// Set a custom buffer/memory budget fallback (e.g., "512MB", "10KB", or raw bytes "104857600")
    #[arg(short, long, value_name = "SIZE")]
    buffer_size: Option<String>,

    /// File backing strategy: auto (default), snapshot, mmap, or pread
    #[arg(long, value_name = "MODE")]
    backing: Option<String>,

    /// Maximum memory budget for automatic backing selection (e.g., "512MB", "4GB")
    #[arg(long, value_name = "SIZE")]
    max_memory: Option<String>,

    /// Forbid memory-mapped I/O (downgrades mmap to positional pread)
    #[arg(long)]
    no_mmap: bool,

    /// Proactively warm OS read-ahead hints when opening mmap files
    #[arg(long)]
    preload: bool,

    /// Force loading files into a 1x-RAM heap snapshot (shorthand for --backing snapshot)
    #[arg(long)]
    snapshot: bool,

    /// Run in standard CLI output/hex dump mode instead of starting the TUI
    #[arg(short, long)]
    cli: bool,

    /// Run in Model Context Protocol (MCP) server mode over stdio JSON-RPC
    #[arg(short, long)]
    mcp: bool,

    /// Include JSON structuredContent alongside TOON text in MCP tool responses (off by default)
    #[arg(long)]
    structured_content: bool,

    /// Workspace root directory confining file access and fuzzy picking (defaults to current directory)
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,

    /// Allow opening files outside the workspace root directory
    #[arg(long)]
    allow_outside_workspace: bool,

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

    /// Chunk size for search threads (e.g., "4MB", "10KB", or raw bytes)
    #[arg(long, value_name = "SIZE")]
    search_chunk_size: Option<String>,
}

/// Robust, cross-platform query for free system memory (delegates to `os_io`).
fn get_free_system_memory() -> Option<u64> {
    hexing_unit::os_io::available_memory_bytes()
}

fn parse_positive_cli_size(flag: &str, raw: &str) -> std::io::Result<u64> {
    let parsed = hexing_unit::buffered_file::size::parse_size(raw).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Invalid size '{}' for {}", raw, flag),
        )
    })?;
    if parsed == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Size for {} must be > 0", flag),
        ));
    }
    Ok(parsed)
}

/// Builds a [`BackingConfig`] from CLI dials combined with live available system memory.
fn resolve_backing_config(args: &Args) -> std::io::Result<BackingConfig> {
    let mode = if args.snapshot {
        BackingMode::Snapshot
    } else if let Some(raw) = args.backing.as_deref() {
        BackingMode::parse(raw).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Invalid --backing mode '{}': expected auto, snapshot, mmap, or pread",
                    raw
                ),
            )
        })?
    } else {
        BackingMode::Auto
    };

    let max_memory_bytes = if let Some(raw) = args.max_memory.as_deref() {
        Some(parse_positive_cli_size("--max-memory", raw)?)
    } else if let Some(raw) = args.buffer_size.as_deref() {
        Some(parse_positive_cli_size("--buffer-size", raw)?)
    } else {
        None
    };

    let available_memory_bytes =
        get_free_system_memory().unwrap_or(DEFAULT_MAX_MEMORY_FALLBACK);

    Ok(BackingConfig {
        mode,
        max_memory_bytes,
        no_mmap: args.no_mmap,
        preload: args.preload,
        heap_snapshot_threshold: DEFAULT_HEAP_SNAPSHOT_THRESHOLD,
        available_memory_bytes,
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolves the effective workspace root: uses explicit `--workspace` if provided, else `cwd`,
/// auto-anchoring to an explicit CLI file's parent directory only when the lexical path itself
/// lies outside `cwd` (never widening `workspace_root` for a symlink inside `cwd`).
fn resolve_workspace_root(explicit_workspace: Option<&Path>, file_path: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit_workspace {
        return dir.to_path_buf();
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let Some(target) = file_path else {
        return cwd;
    };
    let lexical_cwd = normalize_lexical(&cwd);
    let lexical_target = if target.is_absolute() {
        normalize_lexical(target)
    } else {
        normalize_lexical(&cwd.join(target))
    };
    if lexical_target.starts_with(&lexical_cwd) {
        return cwd;
    }
    let canonical_cwd = std::fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
    let canonical_target = std::fs::canonicalize(target).unwrap_or(lexical_target);
    if canonical_target.starts_with(&canonical_cwd) {
        return cwd;
    }
    canonical_target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(cwd)
}

fn run_cli_stub(file_path: PathBuf, capacity: usize) -> std::io::Result<()> {
    println!("Entering CLI hex dump mode for: {}", file_path.display());
    println!("Allocated buffer capacity: {} bytes", capacity);
    Ok(())
}

fn run_mcp_server(
    workspace_root: PathBuf,
    allow_outside_workspace: bool,
    emit_structured_content: bool,
    file_path: Option<PathBuf>,
    capacity: usize,
    backing_config: BackingConfig,
) -> std::io::Result<()> {
    let mut engine = FileEngine::new(workspace_root, capacity);
    engine.set_workspace_boundary_enforcement(!allow_outside_workspace);
    engine.set_backing_config(backing_config);
    if let Some(path) = file_path {
        engine
            .open_file(&path)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    let plugin_manager = hexing_unit::plugin::PluginManager::new();
    let mut mcp_server = hexing_unit::mcp::McpServer::new(engine, plugin_manager);
    mcp_server.set_emit_structured_content(emit_structured_content);

    let reader = std::io::BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    mcp_server.run_stdio(reader, stdout.lock())
}

fn run_tui(
    workspace_root: PathBuf,
    allow_outside_workspace: bool,
    file_path: PathBuf,
    capacity: usize,
    config: hexing_unit::config::Config,
    backing_config: BackingConfig,
) -> std::io::Result<()> {
    let mut engine = FileEngine::new(workspace_root, capacity);
    engine.set_workspace_boundary_enforcement(!allow_outside_workspace);
    engine.set_backing_config(backing_config);
    engine
        .open_file(&file_path)
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let terminal = ratatui::init();
    let size = terminal.size().unwrap_or(ratatui::layout::Size::new(
        FALLBACK_TERMINAL_WIDTH,
        FALLBACK_TERMINAL_HEIGHT,
    ));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::new(engine, config, initial_size);
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::other(e.to_string()));
    ratatui::restore();
    result
}

fn run_tui_welcome(
    workspace_root: PathBuf,
    allow_outside_workspace: bool,
    config: hexing_unit::config::Config,
    backing_config: BackingConfig,
) -> std::io::Result<()> {
    let free_mem = get_free_system_memory().unwrap_or(FALLBACK_FREE_MEM_LIMIT);
    let target_size = (free_mem as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64;
    let capacity_bytes = std::cmp::max(MIN_SENSIBLE_BUFFER_SIZE, target_size) as usize;

    let mut engine = FileEngine::new(workspace_root, capacity_bytes);
    engine.set_workspace_boundary_enforcement(!allow_outside_workspace);
    engine.set_backing_config(backing_config);

    let terminal = ratatui::init();
    let size = terminal.size().unwrap_or(ratatui::layout::Size::new(
        FALLBACK_TERMINAL_WIDTH,
        FALLBACK_TERMINAL_HEIGHT,
    ));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::new(engine, config, initial_size);
    let result = app
        .run(terminal)
        .map_err(|e| std::io::Error::other(e.to_string()));
    ratatui::restore();
    result
}

fn build_config_from_args(args: &Args) -> hexing_unit::config::Config {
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
    config
}

fn resolve_buffer_capacity(custom_size: Option<&str>, file_len: u64) -> usize {
    let capacity_bytes = if let Some(size_str) = custom_size {
        hexing_unit::buffered_file::size::parse_size(size_str).unwrap_or(FALLBACK_FREE_MEM_LIMIT)
    } else {
        let free_mem = get_free_system_memory().unwrap_or(FALLBACK_FREE_MEM_LIMIT);
        let target_size = (free_mem as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64;
        std::cmp::max(MIN_SENSIBLE_BUFFER_SIZE, target_size)
    };
    std::cmp::min(file_len, capacity_bytes) as usize
}

fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let config = build_config_from_args(&args);
    let backing_config = resolve_backing_config(&args)?;
    let workspace_root =
        resolve_workspace_root(args.workspace.as_deref(), args.file_path.as_deref());

    if let Some(file_path) = args.file_path {
        let file_metadata = std::fs::metadata(&file_path)?;
        let final_capacity =
            resolve_buffer_capacity(args.buffer_size.as_deref(), file_metadata.len());

        if args.mcp {
            run_mcp_server(
                workspace_root,
                args.allow_outside_workspace,
                args.structured_content,
                Some(file_path),
                final_capacity,
                backing_config,
            )?;
        } else if args.cli {
            run_cli_stub(file_path, final_capacity)?;
        } else {
            run_tui(
                workspace_root,
                args.allow_outside_workspace,
                file_path,
                final_capacity,
                config,
                backing_config,
            )?;
        }
    } else if args.mcp {
        let default_capacity = args
            .buffer_size
            .as_deref()
            .and_then(hexing_unit::buffered_file::size::parse_size)
            .unwrap_or((FALLBACK_FREE_MEM_LIMIT as f64 * DEFAULT_FREE_MEM_PERCENTAGE) as u64)
            as usize;
        run_mcp_server(
            workspace_root,
            args.allow_outside_workspace,
            args.structured_content,
            None,
            default_capacity,
            backing_config,
        )?;
    } else if args.cli {
        eprintln!("Error: CLI hex dump mode requires a file path argument.");
        std::process::exit(1);
    } else {
        run_tui_welcome(
            workspace_root,
            args.allow_outside_workspace,
            config,
            backing_config,
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_workspace_root_explicit_and_auto_anchor() {
        let explicit = PathBuf::from("/tmp/explicit_ws");
        assert_eq!(
            resolve_workspace_root(Some(&explicit), None),
            explicit
        );

        let base = std::env::temp_dir().join("hexing_main_ws_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let file_in_tmp = base.join("sample.bin");
        std::fs::write(&file_in_tmp, b"abc").unwrap();

        let resolved = resolve_workspace_root(None, Some(&file_in_tmp));
        let canonical_base = std::fs::canonicalize(&base).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let canonical_cwd = std::fs::canonicalize(&cwd).unwrap();
        if canonical_base.starts_with(&canonical_cwd) {
            assert_eq!(resolved, cwd);
        } else {
            assert_eq!(resolved, canonical_base);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_cli_structured_content_flag_defaults_false_and_parses_true() {
        let default_args = Args::try_parse_from(["hexing_unit", "--mcp"]).unwrap();
        assert!(default_args.mcp);
        assert!(!default_args.structured_content);

        let opt_in_args =
            Args::try_parse_from(["hexing_unit", "--mcp", "--structured-content"]).unwrap();
        assert!(opt_in_args.mcp);
        assert!(opt_in_args.structured_content);
    }

    #[test]
    fn test_resolve_backing_config_cli_dials() {
        let default_args = Args::try_parse_from(["hexing_unit"]).unwrap();
        let default_cfg = resolve_backing_config(&default_args).unwrap();
        assert_eq!(default_cfg.mode, BackingMode::Auto);
        assert!(default_cfg.max_memory_bytes.is_none());
        assert!(!default_cfg.no_mmap);
        assert!(!default_cfg.preload);

        let dialed_args = Args::try_parse_from([
            "hexing_unit",
            "--backing",
            "mmap",
            "--max-memory",
            "512MB",
            "--no-mmap",
            "--preload",
        ])
        .unwrap();
        let dialed_cfg = resolve_backing_config(&dialed_args).unwrap();
        assert_eq!(dialed_cfg.mode, BackingMode::Mmap);
        assert_eq!(
            dialed_cfg.max_memory_bytes,
            Some(512 * hexing_unit::config::BYTES_PER_MB)
        );
        assert!(dialed_cfg.no_mmap);
        assert!(dialed_cfg.preload);

        // --buffer-size acts as fallback RAM budget when --max-memory is unset
        let buf_args = Args::try_parse_from(["hexing_unit", "--buffer-size", "64MB"]).unwrap();
        let buf_cfg = resolve_backing_config(&buf_args).unwrap();
        assert_eq!(
            buf_cfg.max_memory_bytes,
            Some(64 * hexing_unit::config::BYTES_PER_MB)
        );

        let snap_args =
            Args::try_parse_from(["hexing_unit", "--backing", "pread", "--snapshot"]).unwrap();
        let snap_cfg = resolve_backing_config(&snap_args).unwrap();
        assert_eq!(snap_cfg.mode, BackingMode::Snapshot);

        // Invalid --backing and zero/invalid --max-memory are rejected cleanly
        let bad_backing = Args::try_parse_from(["hexing_unit", "--backing", "bogus"]).unwrap();
        assert!(resolve_backing_config(&bad_backing).is_err());

        let zero_mem = Args::try_parse_from(["hexing_unit", "--max-memory", "0"]).unwrap();
        assert!(resolve_backing_config(&zero_mem).is_err());
    }
}
