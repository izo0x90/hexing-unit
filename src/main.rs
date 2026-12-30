use std::io::BufWriter;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use hexing_unit::app_config::{AppConfig, CliConfigOverrides, HexWidthMode};
use hexing_unit::backing::{BackingConfig, BackingMode};
use hexing_unit::buffered_file::size::parse_offset_or_size;
use hexing_unit::capabilities::{render_agent_help, render_cli_human_footer};
use hexing_unit::cli_transform::{run_derive_command, DeriveArgs};
use hexing_unit::cli::{
    run_config_command, run_context_command, run_diff_command, run_dump_command,
    run_plugin_tool_command, run_plugins_command, run_search_command, CliError, ConfigSubcommand,
    ContextArgs, DiffArgs, DumpArgs,
    OutputFormat, PluginToolArgs, PluginsArgs, SearchArgs,
};
use hexing_unit::config::{
    TuiRuntimeConfig, FALLBACK_TERMINAL_HEIGHT, FALLBACK_TERMINAL_WIDTH, TRANSFORMER_ID_HEX_SYMBOL,
};
use hexing_unit::engine::FileEngine;
use hexing_unit::plugin::PluginManager;
use hexing_unit::ui;

#[derive(Subcommand, Debug, Clone)]
enum Command {
    /// Stream bounded hex, plain-text, or plugin view output of a file
    Dump(DumpArgs),
    /// Read a bounded context window [offset-before, offset+after) around an anchor offset
    Context(ContextArgs),
    /// Search one or more files using regex, literal (-F), or masked hex patterns (--hex) with optional context (-C)
    Search(SearchArgs),
    /// SIMD-accelerated streaming binary diff between two files
    Diff(DiffArgs),
    /// Carve and transform a byte range (slice, xor, rot, rol, ror, zlib, gzip, deflate, base64, hex_decode)
    Derive(DeriveArgs),
    /// List built-in views, loaded C-ABI plugins, and exported plugin tools
    Plugins(PluginsArgs),
    /// Invoke a loaded C-ABI plugin tool directly on a bounded file slice
    Plugin(PluginToolArgs),
    /// Manage configuration files (init, path, show)
    Config {
        #[command(subcommand)]
        command: ConfigSubcommand,
    },
}

#[derive(Parser, Debug)]
#[command(
    name = "hexing-unit",
    version,
    about = "A hyper-efficient hex, text, and plugin viewer for giant files (TUI, CLI, and Pure-TOON MCP).",
    after_help = render_cli_human_footer()
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to the file to open in TUI, MCP, or --cli mode
    #[arg(value_name = "FILE")]
    file_path: Option<PathBuf>,

    /// Emit compact Pure-TOON v4.4 reference for AI agents (including loaded plugins)
    #[arg(long = "agent-help")]
    agent_help: bool,

    /// Explicit path to a TOML configuration file (overrides XDG default)
    #[arg(long = "config", value_name = "PATH", global = true)]
    config: Option<PathBuf>,

    /// Additional directory to scan for C-ABI plugins (may be repeated)
    #[arg(long = "plugin-dir", value_name = "DIR", global = true)]
    plugin_dir: Vec<PathBuf>,

    /// Disable dynamic C-ABI plugin loading (built-in views only)
    #[arg(long = "no-plugins", global = true)]
    no_plugins: bool,

    /// Explicit Vim colorscheme theme file path
    #[arg(long = "theme", value_name = "PATH", global = true)]
    theme: Option<PathBuf>,

    /// Explicit keymap file path
    #[arg(long = "keymap", value_name = "PATH", global = true)]
    keymap: Option<PathBuf>,

    /// TUI hex bytes-per-row sizing: pow2, auto, or integer 1..=256
    #[arg(long = "hex-width", value_name = "MODE", global = true)]
    hex_width: Option<String>,

    /// Maximum single read_bytes / plugin slice budget (e.g., "64KiB", "1MiB")
    #[arg(long = "max-read-bytes", value_name = "SIZE", global = true)]
    max_read_bytes: Option<String>,

    /// Set a custom buffer/memory budget fallback (e.g., "512MB", "10KB", or raw bytes)
    #[arg(short, long, value_name = "SIZE", global = true)]
    buffer_size: Option<String>,

    /// File backing strategy: auto (default), snapshot, mmap, or pread
    #[arg(long, value_name = "MODE", global = true)]
    backing: Option<String>,

    /// Maximum memory budget for automatic backing selection (e.g., "512MB", "4GB")
    #[arg(long, value_name = "SIZE", global = true)]
    max_memory: Option<String>,

    /// Forbid memory-mapped I/O (downgrades mmap to positional pread)
    #[arg(long, global = true)]
    no_mmap: bool,

    /// Proactively warm OS read-ahead hints when opening mmap files
    #[arg(long, global = true)]
    preload: bool,

    /// Force loading files into a 1x-RAM heap snapshot (shorthand for --backing snapshot)
    #[arg(long, global = true)]
    snapshot: bool,

    /// Run in standard CLI hex dump mode instead of starting the TUI (alias for `dump`)
    #[arg(short, long)]
    cli: bool,

    /// Run in Model Context Protocol (MCP) server mode over stdio JSON-RPC
    #[arg(short, long)]
    mcp: bool,

    /// Include JSON structuredContent alongside TOON text in MCP tool responses (off by default)
    #[arg(long)]
    structured_content: bool,

    /// Workspace root directory confining file access and fuzzy picking (defaults to current directory)
    #[arg(long, value_name = "DIR", global = true)]
    workspace: Option<PathBuf>,

    /// Allow opening files outside the workspace root directory
    #[arg(long, global = true)]
    allow_outside_workspace: bool,

    /// Minimum width of the preview pane in the fuzzy file picker
    #[arg(long, value_name = "WIDTH")]
    picker_min_width: Option<u16>,

    /// Patterns to ignore during file search
    #[arg(long, value_name = "PATTERNS", value_delimiter = ',')]
    picker_ignore: Vec<String>,

    /// Disable use of .gitignore files
    #[arg(long, global = true)]
    no_gitignore: bool,

    /// Maximum number of search matches to load
    #[arg(long, value_name = "LIMIT")]
    match_limit: Option<usize>,

    /// Chunk size for search threads (e.g., "4MB", "10KB", or raw bytes)
    #[arg(long, value_name = "SIZE")]
    search_chunk_size: Option<String>,
}

fn parse_positive_cli_size(flag: &str, raw: &str) -> Result<u64, CliError> {
    let parsed = parse_offset_or_size(raw)
        .map_err(|e| CliError::usage(format!("invalid size '{}' for {}: {}", raw, flag, e)))?;
    if parsed == 0 {
        return Err(CliError::usage(format!("size for {} must be > 0", flag)));
    }
    Ok(parsed)
}

fn build_cli_overrides(args: &Args) -> Result<CliConfigOverrides, CliError> {
    let hex_width_mode = match args.hex_width.as_deref() {
        Some(raw) => Some(HexWidthMode::parse_cli(raw)?),
        None => None,
    };
    let max_read_bytes = match args.max_read_bytes.as_deref() {
        Some(raw) => {
            let bytes = parse_positive_cli_size("--max-read-bytes", raw)?;
            let as_usize = usize::try_from(bytes).map_err(|_| {
                CliError::usage(format!("--max-read-bytes '{}' overflows usize", raw))
            })?;
            Some(as_usize)
        }
        None => None,
    };
    let max_ram_budget_bytes = if let Some(raw) = args.max_memory.as_deref() {
        Some(parse_positive_cli_size("--max-memory", raw)?)
    } else if let Some(raw) = args.buffer_size.as_deref() {
        Some(parse_positive_cli_size("--buffer-size", raw)?)
    } else {
        None
    };

    Ok(CliConfigOverrides {
        theme_path: args.theme.clone(),
        keymap_path: args.keymap.clone(),
        hex_width_mode,
        max_read_bytes,
        extra_plugin_dirs: args.plugin_dir.clone(),
        no_plugins: args.no_plugins,
        max_ram_budget_bytes,
        include_hidden: None,
        respect_gitignore: args.no_gitignore.then_some(false),
    })
}

/// Builds a [`BackingConfig`] from CLI dials layered over [`AppConfig::backing`]
/// combined with live available system memory.
fn resolve_backing_config(args: &Args, app_config: &AppConfig) -> Result<BackingConfig, CliError> {
    let mode = if args.snapshot {
        BackingMode::Snapshot
    } else if let Some(raw) = args.backing.as_deref() {
        BackingMode::parse(raw).ok_or_else(|| {
            CliError::usage(format!(
                "invalid --backing mode '{}': expected auto, snapshot, mmap, or pread",
                raw
            ))
        })?
    } else {
        BackingMode::Auto
    };

    let explicit_mem = if let Some(raw) = args.max_memory.as_deref() {
        Some(parse_positive_cli_size("--max-memory", raw)?)
    } else if let Some(raw) = args.buffer_size.as_deref() {
        Some(parse_positive_cli_size("--buffer-size", raw)?)
    } else {
        None
    };

    let available_memory_bytes = hexing_unit::os_io::available_memory_bytes()
        .unwrap_or(app_config.backing.max_ram_budget_bytes);

    Ok(BackingConfig {
        mode,
        max_memory_bytes: explicit_mem,
        no_mmap: args.no_mmap,
        preload: args.preload,
        heap_snapshot_threshold: app_config.backing.mmap_min_bytes,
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

fn run_mcp_server(
    workspace_root: PathBuf,
    allow_outside_workspace: bool,
    emit_structured_content: bool,
    file_path: Option<PathBuf>,
    app_config: &AppConfig,
    backing_config: BackingConfig,
    plugin_manager: PluginManager,
) -> Result<(), CliError> {
    let mut engine = FileEngine::with_config(workspace_root, app_config);
    engine.set_workspace_boundary_enforcement(!allow_outside_workspace);
    engine.set_backing_config(backing_config);
    if let Some(path) = file_path {
        engine.open_file(&path)?;
    }
    let mut mcp_server = hexing_unit::mcp::McpServer::with_config(engine, plugin_manager, app_config.mcp.clone());
    mcp_server.set_emit_structured_content(emit_structured_content);

    let reader = std::io::BufReader::new(std::io::stdin());
    let stdout = std::io::stdout();
    mcp_server.run_stdio(reader, stdout.lock())?;
    Ok(())
}

fn run_tui(
    workspace_root: PathBuf,
    allow_outside_workspace: bool,
    file_path: Option<PathBuf>,
    tui_config: TuiRuntimeConfig,
    backing_config: BackingConfig,
    plugin_manager: PluginManager,
) -> Result<(), CliError> {
    let mut engine = FileEngine::with_config(workspace_root, &tui_config.app);
    engine.set_workspace_boundary_enforcement(!allow_outside_workspace);
    engine.set_backing_config(backing_config);
    if let Some(path) = file_path {
        engine.open_file(&path)?;
    }

    let terminal = ratatui::init();
    let size = terminal.size().unwrap_or(ratatui::layout::Size::new(
        FALLBACK_TERMINAL_WIDTH,
        FALLBACK_TERMINAL_HEIGHT,
    ));
    let initial_size = ratatui::layout::Rect::new(0, 0, size.width, size.height);
    let mut app = ui::UIApp::with_plugin_manager(engine, tui_config, plugin_manager, initial_size);
    let result = app.run(terminal);
    ratatui::restore();
    result?;
    Ok(())
}

fn apply_picker_cli_overrides(args: &Args, tui_cfg: &mut TuiRuntimeConfig) -> Result<(), CliError> {
    if let Some(min_width) = args.picker_min_width {
        tui_cfg.picker.min_preview_width = min_width;
    }
    if !args.picker_ignore.is_empty() {
        tui_cfg.picker.ignore_patterns = args.picker_ignore.clone();
    }
    if args.no_gitignore {
        tui_cfg.picker.use_gitignore = false;
    }
    if let Some(limit) = args.match_limit {
        tui_cfg.picker.match_limit = limit;
    }
    if let Some(ref chunk_size_str) = args.search_chunk_size {
        let bytes = parse_positive_cli_size("--search-chunk-size", chunk_size_str)?;
        tui_cfg.picker.search_chunk_size = usize::try_from(bytes).unwrap_or(usize::MAX);
    }
    Ok(())
}

fn emit_plugin_warnings(warnings: &[hexing_unit::plugin::PluginLoadWarning]) {
    for w in warnings {
        eprintln!("warning: plugin {}: {}", w.path.display(), w.message);
    }
}

fn dispatch_subcommand(
    cmd: Command,
    app_config: &AppConfig,
    backing_config: &BackingConfig,
    plugin_manager: &PluginManager,
    plugin_warnings: &[hexing_unit::plugin::PluginLoadWarning],
) -> Result<u8, CliError> {
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    match cmd {
        Command::Plugins(p_args) => {
            run_plugins_command(&p_args, plugin_manager, plugin_warnings, &mut writer)
        }
        Command::Dump(d_args) => {
            emit_plugin_warnings(plugin_warnings);
            run_dump_command(&d_args, backing_config, plugin_manager, app_config.mcp.max_read_bytes, &mut writer)
        }
        Command::Context(c_args) => {
            run_context_command(&c_args, backing_config, app_config.mcp.max_read_bytes, &mut writer)
        }
        Command::Search(s_args) => run_search_command(&s_args, backing_config, &mut writer),
        Command::Diff(diff_args) => run_diff_command(&diff_args, backing_config, &mut writer),
        Command::Derive(derive_args) => run_derive_command(&derive_args, backing_config, &mut writer),
        Command::Plugin(pt_args) => {
            emit_plugin_warnings(plugin_warnings);
            run_plugin_tool_command(
                &pt_args,
                backing_config,
                plugin_manager,
                app_config.mcp.max_read_bytes,
                &mut writer,
            )
        }
        Command::Config { .. } => Ok(0),
    }
}

fn run_default_mode(
    args: Args,
    app_config: AppConfig,
    backing_config: BackingConfig,
    plugin_manager: PluginManager,
) -> Result<u8, CliError> {
    let workspace_root =
        resolve_workspace_root(args.workspace.as_deref(), args.file_path.as_deref());
    if args.mcp {
        run_mcp_server(
            workspace_root,
            args.allow_outside_workspace,
            args.structured_content,
            args.file_path,
            &app_config,
            backing_config,
            plugin_manager,
        )?;
        return Ok(0);
    }
    if args.cli {
        let Some(file_path) = args.file_path else {
            return Err(CliError::usage(
                "CLI hex dump mode (--cli) requires a FILE argument (or use `hexing-unit dump <FILE>`)",
            ));
        };
        let dump_args = DumpArgs {
            file: file_path,
            offset: "0".to_string(),
            length: None,
            width: hexing_unit::config::CLI_ADDR_HEX_DIGITS_64,
            view: TRANSFORMER_ID_HEX_SYMBOL.to_string(),
            format: OutputFormat::Human,
        };
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        return run_dump_command(&dump_args, &backing_config, &plugin_manager, app_config.mcp.max_read_bytes, &mut writer);
    }
    let mut tui_config = TuiRuntimeConfig::from_app_config(app_config)?;
    apply_picker_cli_overrides(&args, &mut tui_config)?;
    run_tui(
        workspace_root,
        args.allow_outside_workspace,
        args.file_path,
        tui_config,
        backing_config,
        plugin_manager,
    )?;
    Ok(0)
}

fn run_app(args: Args) -> Result<u8, CliError> {
    let env_fn = |k: &str| std::env::var(k).ok();
    let exe_path = std::env::current_exe().ok();
    if let Some(Command::Config {
        command: sub @ (ConfigSubcommand::Init { .. } | ConfigSubcommand::Path),
    }) = &args.command
    {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        return run_config_command(
            sub,
            args.config.as_deref(),
            &CliConfigOverrides::default(),
            env_fn,
            exe_path.as_deref(),
            &mut writer,
        );
    }

    let overrides = build_cli_overrides(&args)?;
    if let Some(Command::Config {
        command: sub @ ConfigSubcommand::Show,
    }) = &args.command
    {
        let stdout = std::io::stdout();
        let mut writer = BufWriter::new(stdout.lock());
        return run_config_command(
            sub,
            args.config.as_deref(),
            &overrides,
            env_fn,
            exe_path.as_deref(),
            &mut writer,
        );
    }

    let (app_config, _source_path) = AppConfig::load_with_env_and_exe(
        args.config.as_deref(),
        &overrides,
        env_fn,
        exe_path.as_deref(),
    )?;
    let (plugin_manager, plugin_warnings) = PluginManager::from_config(&app_config.plugins);
    if args.agent_help {
        print!("{}", render_agent_help(&plugin_manager.all_plugin_tool_specs()));
        return Ok(0);
    }

    let backing_config = resolve_backing_config(&args, &app_config)?;
    if let Some(cmd) = args.command {
        return dispatch_subcommand(
            cmd,
            &app_config,
            &backing_config,
            &plugin_manager,
            &plugin_warnings,
        );
    }
    emit_plugin_warnings(&plugin_warnings);
    run_default_mode(args, app_config, backing_config, plugin_manager)
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run_app(args) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("Error: {}", err);
            ExitCode::from(err.exit_code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_workspace_root_explicit_and_auto_anchor() {
        let explicit = PathBuf::from("/tmp/explicit_ws");
        assert_eq!(resolve_workspace_root(Some(&explicit), None), explicit);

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
        let default_args = Args::try_parse_from(["hexing-unit", "--mcp"]).unwrap();
        assert!(default_args.mcp);
        assert!(!default_args.structured_content);

        let opt_in_args =
            Args::try_parse_from(["hexing-unit", "--mcp", "--structured-content"]).unwrap();
        assert!(opt_in_args.mcp);
        assert!(opt_in_args.structured_content);
    }

    #[test]
    fn test_resolve_backing_config_cli_dials() {
        let app_cfg = AppConfig::default();
        let default_args = Args::try_parse_from(["hexing-unit"]).unwrap();
        let default_cfg = resolve_backing_config(&default_args, &app_cfg).unwrap();
        assert_eq!(default_cfg.mode, BackingMode::Auto);
        assert!(default_cfg.max_memory_bytes.is_none());
        assert!(!default_cfg.no_mmap);
        assert!(!default_cfg.preload);

        let dialed_args = Args::try_parse_from([
            "hexing-unit",
            "--backing",
            "mmap",
            "--max-memory",
            "512MB",
            "--no-mmap",
            "--preload",
        ])
        .unwrap();
        let dialed_cfg = resolve_backing_config(&dialed_args, &app_cfg).unwrap();
        assert_eq!(dialed_cfg.mode, BackingMode::Mmap);
        assert_eq!(
            dialed_cfg.max_memory_bytes,
            Some(512 * hexing_unit::config::BYTES_PER_MB)
        );
        assert!(dialed_cfg.no_mmap);
        assert!(dialed_cfg.preload);

        let buf_args = Args::try_parse_from(["hexing-unit", "--buffer-size", "64MB"]).unwrap();
        let buf_cfg = resolve_backing_config(&buf_args, &app_cfg).unwrap();
        assert_eq!(
            buf_cfg.max_memory_bytes,
            Some(64 * hexing_unit::config::BYTES_PER_MB)
        );

        let snap_args =
            Args::try_parse_from(["hexing-unit", "--backing", "pread", "--snapshot"]).unwrap();
        let snap_cfg = resolve_backing_config(&snap_args, &app_cfg).unwrap();
        assert_eq!(snap_cfg.mode, BackingMode::Snapshot);

        let bad_backing = Args::try_parse_from(["hexing-unit", "--backing", "bogus"]).unwrap();
        assert!(resolve_backing_config(&bad_backing, &app_cfg).is_err());

        let zero_mem = Args::try_parse_from(["hexing-unit", "--max-memory", "0"]).unwrap();
        assert!(resolve_backing_config(&zero_mem, &app_cfg).is_err());
    }
}
