//! Native CLI subcommands (`dump`, `context`, `search`, `diff`, `plugins`, `plugin`, `config`).
//!
//! All commands stream through `BackingReadHandle::read_at_guarded` with bounded
//! memory, share `AppConfig`/`PluginManager`/`size::parse_offset_or_size` with the
//! TUI and MCP server, and follow strict Unix exit-code semantics:
//! - `0`: success / search match found / diff files equal
//! - `1`: search no match / diff files differ
//! - `2`: invalid arguments, config error, I/O error, or runtime failure

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};

use crate::app_config::{
    export_default_config, render_effective_config_toml, AppConfig, CliConfigOverrides,
};
use crate::backing::{BackingConfig, BackingReadHandle, FileBacking};
use crate::buffered_file::size::parse_offset_or_size;
use crate::config::{
    CLI_ADDR_HEX_DIGITS_32, CLI_ADDR_HEX_DIGITS_64, CLI_ASCII_PRINTABLE_MAX,
    CLI_ASCII_PRINTABLE_MIN, CLI_HEADER_INIT_CAP, CLI_HEX_CELL_STRIDE, CLI_OUTPUT_INIT_CAP,
    CLI_STREAM_CHUNK_BYTES, CLI_TOON_ROW_MULT, CLI_TOON_ROW_OVERHEAD,
    HARD_MAX_HEX_WIDTH, HARD_MAX_MCP_READ_BYTES,
    TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::plugin::{PluginLoadWarning, PluginManager, PluginToolArgs as ToolArgsMap, PluginToolSpec};
use crate::toon::{encode_hex_lower, ToonWriter};

pub use crate::cli_ops::{run_context_command, run_diff_command, run_search_command};

/// Output format shared across all native CLI subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum OutputFormat {
    #[default]
    Human,
    Toon,
    Json,
}

/// Structured CLI error carrying an explicit process exit code (default `2`).
#[derive(Debug, Clone)]
pub struct CliError {
    pub message: String,
    pub exit_code: u8,
}

impl CliError {
    pub fn runtime(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            exit_code: 2,
        }
    }

    pub fn usage(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            exit_code: 2,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::runtime(e.to_string())
    }
}

impl From<crate::Error> for CliError {
    fn from(e: crate::Error) -> Self {
        Self::runtime(e.to_string())
    }
}

impl From<crate::app_config::ConfigError> for CliError {
    fn from(e: crate::app_config::ConfigError) -> Self {
        Self::runtime(e.to_string())
    }
}

#[derive(Args, Debug, Clone)]
pub struct DumpArgs {
    /// File to inspect
    #[arg(value_name = "FILE")]
    pub file: PathBuf,

    /// Starting byte offset (supports decimal, 0xHEX, KiB/MiB/KB/MB)
    #[arg(short = 'o', long = "offset", value_name = "OFFSET", default_value = "0")]
    pub offset: String,

    /// Number of bytes to dump (defaults to entire file for hex/text, 1 MiB for plugins)
    #[arg(short = 'l', long = "length", value_name = "SIZE")]
    pub length: Option<String>,

    /// Bytes per row for hex output (1..=256)
    #[arg(short = 'w', long = "width", value_name = "N", default_value_t = 16)]
    pub width: usize,

    /// View transformer to render: hex (default), plain_text, or a loaded plugin ID
    #[arg(long = "view", value_name = "VIEW_ID", default_value = TRANSFORMER_ID_HEX_SYMBOL)]
    pub view: String,

    /// Output format: human (default), toon, or json
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Args, Debug, Clone)]
pub struct SearchArgs {
    /// Pattern to search for (regex by default, or hex bytes / literal string)
    #[arg(value_name = "PATTERN")]
    pub pattern: String,

    /// One or more files to search
    #[arg(value_name = "FILE", required = true)]
    pub files: Vec<PathBuf>,

    /// Interpret PATTERN as hex byte pairs with optional wildcards (`??`, `?`, `4?`, `?5`, `0x4?`, `\\x48\\x??`)
    #[arg(long = "hex")]
    pub hex: bool,

    /// Interpret PATTERN as a literal byte/text string (no regex metacharacters or \c/\C modifiers)
    #[arg(short = 'F', long = "literal")]
    pub literal: bool,

    /// Case-insensitive ASCII/UTF-8 search
    #[arg(short = 'i', long = "ignore-case")]
    pub ignore_case: bool,

    /// Starting byte offset per file (supports decimal, 0xHEX, KiB/MiB/KB/MB)
    #[arg(short = 'o', long = "offset", value_name = "OFFSET", default_value = "0")]
    pub offset: String,

    /// Maximum bytes to scan per file from --offset (defaults to EOF)
    #[arg(short = 'l', long = "length", value_name = "SIZE")]
    pub length: Option<String>,

    /// Maximum total matches to return across all files (0 = unlimited)
    #[arg(short = 'm', long = "max-matches", value_name = "N", default_value_t = 0)]
    pub max_matches: usize,

    /// Surrounding context bytes before and after each match (0..=512, default 0)
    #[arg(short = 'C', long = "context-bytes", value_name = "N", default_value_t = 0)]
    pub context_bytes: usize,

    /// Output format: human (default), toon, or json
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Args, Debug, Clone)]
pub struct ContextArgs {
    /// File to inspect
    #[arg(value_name = "FILE")]
    pub file: PathBuf,

    /// Anchor byte offset (supports decimal, 0xHEX, KiB/MiB/KB/MB)
    #[arg(short = 'o', long = "offset", value_name = "OFFSET", required = true)]
    pub offset: String,

    /// Bytes to read before --offset (default 64)
    #[arg(short = 'B', long = "before", value_name = "SIZE", default_value = "64")]
    pub before: String,

    /// Bytes to read after --offset (default 64)
    #[arg(short = 'A', long = "after", value_name = "SIZE", default_value = "64")]
    pub after: String,

    /// Output format: human (default), toon, or json
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Args, Debug, Clone)]
pub struct DiffArgs {
    /// First file to compare
    #[arg(value_name = "FILE_A")]
    pub file_a: PathBuf,

    /// Second file to compare
    #[arg(value_name = "FILE_B")]
    pub file_b: PathBuf,

    /// Starting byte offset in FILE_A
    #[arg(long = "offset-a", value_name = "OFFSET", default_value = "0")]
    pub offset_a: String,

    /// Starting byte offset in FILE_B
    #[arg(long = "offset-b", value_name = "OFFSET", default_value = "0")]
    pub offset_b: String,

    /// Maximum bytes to compare from starting offsets (defaults to EOF)
    #[arg(short = 'l', long = "length", value_name = "SIZE")]
    pub length: Option<String>,

    /// Stop after reporting at most N differing runs (0 = report all runs to EOF)
    #[arg(short = 'm', long = "max-diffs", value_name = "N", default_value_t = 0)]
    pub max_diffs: usize,

    /// Output format: human (default), toon, or json
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Args, Debug, Clone)]
pub struct PluginsArgs {
    /// Output format: human (default), toon, or json
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Args, Debug, Clone)]
pub struct PluginToolArgs {
    /// Loaded plugin ID or view ID
    #[arg(value_name = "PLUGIN_OR_VIEW")]
    pub plugin_or_view: String,

    /// Tool name exported by the plugin
    #[arg(value_name = "TOOL")]
    pub tool: String,

    /// Target file to read bytes from (optional for stateless tools with slice_policy='none')
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>,

    /// Starting byte offset (supports decimal, 0xHEX, KiB/MiB/KB/MB)
    #[arg(short = 'o', long = "offset", value_name = "OFFSET")]
    pub offset: Option<String>,

    /// Number of bytes to pass to the plugin (defaults to policy pre-read with ByteSource random access; capped at max_read_bytes)
    #[arg(short = 'l', long = "length", value_name = "SIZE")]
    pub length: Option<String>,

    /// Tool argument as key=value (may be repeated; parses JSON literals or strings)
    #[arg(long = "arg", value_name = "KEY=VALUE")]
    pub args: Vec<String>,

    /// Raw JSON object of tool arguments (merged before --arg overrides)
    #[arg(long = "args-json", value_name = "JSON")]
    pub args_json: Option<String>,

    /// Output format: human (pretty JSON, default), toon (Pure-TOON v4.4), or json (compact)
    #[arg(short = 'f', long = "format", value_enum, default_value_t = OutputFormat::Human)]
    pub format: OutputFormat,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigSubcommand {
    /// Export the embedded default configuration to an editable TOML file
    Init {
        /// Destination path (defaults to --config or XDG config path)
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,

        /// Overwrite an existing config file atomically
        #[arg(long = "force")]
        force: bool,
    },
    /// Print the resolved configuration file path without parsing it
    Path,
    /// Print the effective merged configuration as valid TOML with provenance comments
    Show,
}

pub(crate) fn parse_cli_offset(flag: &str, raw: &str) -> Result<u64, CliError> {
    parse_offset_or_size(raw)
        .map_err(|e| CliError::usage(format!("invalid {} '{}': {}", flag, raw, e)))
}

fn ascii_preview_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        if (CLI_ASCII_PRINTABLE_MIN..=CLI_ASCII_PRINTABLE_MAX).contains(&b) {
            s.push(b as char);
        } else {
            s.push('.');
        }
    }
    s
}

pub(crate) fn format_hex_spaced(bytes: &[u8], width: usize) -> String {
    let mut out = String::with_capacity(width.saturating_mul(CLI_HEX_CELL_STRIDE) + 2);
    for idx in 0..width {
        if idx > 0 {
            out.push(' ');
            if width >= CLI_ADDR_HEX_DIGITS_64 && idx == width / 2 {
                out.push(' ');
            }
        }
        if let Some(&b) = bytes.get(idx) {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{:02x}", b));
        } else {
            out.push_str("  ");
        }
    }
    out
}

fn write_json_escaped(out: &mut impl Write, s: &str) -> std::io::Result<()> {
    let encoded = serde_json::to_string(s)
        .map_err(|e| std::io::Error::other(format!("json encode failed: {}", e)))?;
    out.write_all(encoded.as_bytes())
}

fn read_bounded_slice(
    handle: &BackingReadHandle,
    offset: u64,
    slice_len: usize,
) -> Result<Vec<u8>, CliError> {
    let mut data = vec![0u8; slice_len];
    let mut filled = 0usize;
    while filled < slice_len {
        let n = handle.read_at_guarded(
            offset.saturating_add(filled as u64),
            &mut data[filled..slice_len],
        )?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    data.truncate(filled);
    Ok(data)
}

/// Streams a bounded hex, plain-text, or plugin view of a file to `out` in O(1) memory.
pub fn run_dump_command(
    args: &DumpArgs,
    backing_config: &BackingConfig,
    plugin_manager: &PluginManager,
    configured_max_read_bytes: usize,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    if args.width == 0 || args.width > HARD_MAX_HEX_WIDTH {
        return Err(CliError::usage(format!(
            "invalid --width {}: must be between 1 and {}",
            args.width, HARD_MAX_HEX_WIDTH
        )));
    }
    let offset = parse_cli_offset("--offset", &args.offset)?;
    let requested_len = match args.length.as_deref() {
        Some(raw) => Some(parse_cli_offset("--length", raw)?),
        None => None,
    };

    let backing = FileBacking::open(&args.file, backing_config)?;
    let handle = backing.read_handle();
    let file_size = handle.file_size();
    let available = file_size.saturating_sub(offset);
    let view_norm = args.view.trim();

    if view_norm != TRANSFORMER_ID_HEX_SYMBOL
        && view_norm != "hex"
        && view_norm != TRANSFORMER_ID_PLAIN_TEXT
        && view_norm != "text"
    {
        return run_dump_plugin_view(
            args,
            view_norm,
            &handle,
            file_size,
            offset,
            requested_len,
            plugin_manager,
            configured_max_read_bytes,
            out,
        );
    }

    let total_len = requested_len.map(|l| l.min(available)).unwrap_or(available);
    if view_norm == TRANSFORMER_ID_PLAIN_TEXT || view_norm == "text" {
        return stream_dump_plain_text(
            &args.file,
            &handle,
            file_size,
            offset,
            total_len,
            args.format,
            out,
        );
    }
    stream_dump_hex(
        &args.file,
        &handle,
        file_size,
        offset,
        total_len,
        args.width,
        args.format,
        out,
    )
}

fn write_hex_dump_header(
    file_path: &Path,
    file_size: u64,
    offset: u64,
    total_len: u64,
    width: usize,
    row_count: usize,
    format: OutputFormat,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Human => {}
        OutputFormat::Toon => {
            let mut header = String::with_capacity(CLI_HEADER_INIT_CAP);
            {
                let mut w = ToonWriter::new(&mut header);
                w.write_field_str("file", &file_path.to_string_lossy());
                w.write_field_str("view", TRANSFORMER_ID_HEX_SYMBOL);
                w.write_field_u64("offset", offset);
                w.write_field_u64("length", total_len);
                w.write_field_u64("file_size", file_size);
                w.write_field_u64("width", width as u64);
                if row_count == 0 {
                    w.write_empty_array_field("rows");
                } else {
                    w.write_table_header("rows", row_count, &["offset", "hex", "ascii"]);
                }
            }
            out.write_all(header.as_bytes())?;
        }
        OutputFormat::Json => {
            out.write_all(b"{\"file\":")?;
            write_json_escaped(out, &file_path.to_string_lossy())?;
            write!(
                out,
                ",\"view\":\"{}\",\"offset\":{},\"length\":{},\"file_size\":{},\"width\":{},\"rows\":[",
                TRANSFORMER_ID_HEX_SYMBOL, offset, total_len, file_size, width
            )?;
        }
    }
    Ok(())
}

fn write_hex_dump_row(
    row: &[u8],
    row_addr: u64,
    row_idx: u64,
    width: usize,
    addr_digits: usize,
    format: OutputFormat,
    toon_row_buf: &mut String,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Human => {
            let hex_part = format_hex_spaced(row, width);
            let ascii_part = ascii_preview_string(row);
            writeln!(
                out,
                "{:0addr_w$x}  {}  |{}|",
                row_addr,
                hex_part,
                ascii_part,
                addr_w = addr_digits
            )?;
        }
        OutputFormat::Toon => {
            toon_row_buf.clear();
            let hex_part = encode_hex_lower(row);
            let ascii_part = ascii_preview_string(row);
            {
                let mut w = ToonWriter::new(toon_row_buf);
                w.push_raw("  ");
                w.write_hex_u64(row_addr);
                w.push_char('\t');
                w.write_cell_str(&hex_part);
                w.push_char('\t');
                w.write_cell_str(&ascii_part);
                w.push_char('\n');
            }
            out.write_all(toon_row_buf.as_bytes())?;
        }
        OutputFormat::Json => {
            if row_idx > 0 {
                out.write_all(b",")?;
            }
            let hex_part = encode_hex_lower(row);
            let ascii_part = ascii_preview_string(row);
            write!(out, "{{\"offset\":{},\"hex\":\"{}\",\"ascii\":", row_addr, hex_part)?;
            write_json_escaped(out, &ascii_part)?;
            out.write_all(b"}")?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stream_dump_hex(
    file_path: &Path,
    handle: &BackingReadHandle,
    file_size: u64,
    offset: u64,
    total_len: u64,
    width: usize,
    format: OutputFormat,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let row_count = if total_len == 0 {
        0usize
    } else {
        usize::try_from(total_len.div_ceil(width as u64)).unwrap_or(usize::MAX)
    };
    let end_addr = offset.saturating_add(total_len);
    let addr_digits = if end_addr > u32::MAX as u64 {
        CLI_ADDR_HEX_DIGITS_64
    } else {
        CLI_ADDR_HEX_DIGITS_32
    };

    write_hex_dump_header(file_path, file_size, offset, total_len, width, row_count, format, out)?;

    let aligned_chunk = (CLI_STREAM_CHUNK_BYTES / width).max(1) * width;
    let mut buf = vec![0u8; aligned_chunk.min(total_len.max(1) as usize)];
    let mut pos = offset;
    let mut remaining = total_len;
    let mut row_idx = 0u64;
    let mut toon_row_buf =
        String::with_capacity(width.saturating_mul(CLI_TOON_ROW_MULT) + CLI_TOON_ROW_OVERHEAD);

    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = handle.read_at_guarded(pos, &mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        for (chunk_off, row) in buf[..n].chunks(width).enumerate() {
            let row_addr = pos.saturating_add((chunk_off * width) as u64);
            write_hex_dump_row(
                row,
                row_addr,
                row_idx,
                width,
                addr_digits,
                format,
                &mut toon_row_buf,
                out,
            )?;
            row_idx = row_idx.saturating_add(1);
        }
        pos = pos.saturating_add(n as u64);
        remaining = remaining.saturating_sub(n as u64);
    }

    if format == OutputFormat::Json {
        out.write_all(b"]}\n")?;
    }
    out.flush()?;
    Ok(0)
}

fn stream_dump_plain_text(
    file_path: &Path,
    handle: &BackingReadHandle,
    file_size: u64,
    offset: u64,
    total_len: u64,
    format: OutputFormat,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    if format == OutputFormat::Human {
        let mut buf = vec![0u8; CLI_STREAM_CHUNK_BYTES.min(total_len.max(1) as usize)];
        let mut pos = offset;
        let mut remaining = total_len;
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = handle.read_at_guarded(pos, &mut buf[..to_read])?;
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&buf[..n]);
            out.write_all(text.as_bytes())?;
            pos = pos.saturating_add(n as u64);
            remaining = remaining.saturating_sub(n as u64);
        }
        out.flush()?;
        return Ok(0);
    }

    let cap = usize::try_from(total_len).unwrap_or(usize::MAX);
    if cap > HARD_MAX_MCP_READ_BYTES {
        return Err(CliError::usage(format!(
            "plain_text dump in {:?} format is bounded to {} bytes (requested {}; pass --length or use --format human)",
            format, HARD_MAX_MCP_READ_BYTES, total_len
        )));
    }
    let data = read_bounded_slice(handle, offset, cap)?;
    let text = String::from_utf8_lossy(&data);
    write_structured_view_output(
        file_path,
        TRANSFORMER_ID_PLAIN_TEXT,
        offset,
        data.len() as u64,
        file_size,
        "text",
        &text,
        format,
        out,
    )?;
    out.flush()?;
    Ok(0)
}

fn write_structured_view_output(
    file_path: &Path,
    view_id: &str,
    offset: u64,
    length: u64,
    file_size: u64,
    body_key: &str,
    body: &str,
    format: OutputFormat,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Human => {
            out.write_all(body.as_bytes())?;
            if !body.ends_with('\n') {
                out.write_all(b"\n")?;
            }
        }
        OutputFormat::Toon => {
            let mut buf = String::with_capacity(body.len().saturating_add(CLI_HEADER_INIT_CAP));
            {
                let mut w = ToonWriter::new(&mut buf);
                w.write_field_str("file", &file_path.to_string_lossy());
                w.write_field_str("view", view_id);
                w.write_field_u64("offset", offset);
                w.write_field_u64("length", length);
                w.write_field_u64("file_size", file_size);
                w.write_field_str(body_key, body);
            }
            out.write_all(buf.as_bytes())?;
        }
        OutputFormat::Json => {
            let mut map = serde_json::Map::new();
            map.insert(
                "file".to_string(),
                serde_json::Value::String(file_path.to_string_lossy().into_owned()),
            );
            map.insert("view".to_string(), serde_json::Value::String(view_id.to_string()));
            map.insert("offset".to_string(), serde_json::Value::from(offset));
            map.insert("length".to_string(), serde_json::Value::from(length));
            map.insert("file_size".to_string(), serde_json::Value::from(file_size));
            map.insert(body_key.to_string(), serde_json::Value::String(body.to_string()));
            writeln!(out, "{}", serde_json::Value::Object(map))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_dump_plugin_view(
    args: &DumpArgs,
    view_id: &str,
    handle: &BackingReadHandle,
    file_size: u64,
    offset: u64,
    requested_len: Option<u64>,
    plugin_manager: &PluginManager,
    configured_max_read_bytes: usize,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let mut transformer = plugin_manager.create_transformer(view_id).map_err(|e| {
        CliError::usage(format!(
            "unknown view '{}': {} (run `hexing-unit plugins` to list available views)",
            view_id, e
        ))
    })?;
    let (default_len, ceiling) = crate::plugin_tools::resolve_plugin_slice_bounds(
        configured_max_read_bytes,
        crate::plugin_tools::PluginSlicePolicy::FileHead,
    );
    let available = file_size.saturating_sub(offset);
    let slice_len = match requested_len {
        Some(req) => {
            if req > ceiling as u64 {
                return Err(CliError::usage(format!(
                    "plugin view --length {} exceeds ceiling {} bytes",
                    req, ceiling
                )));
            }
            req.min(available) as usize
        }
        None => available.min(default_len as u64) as usize,
    };

    let data = read_bounded_slice(handle, offset, slice_len)?;
    transformer.transform_bounded_with_source(
        &data,
        args.width.max(1),
        usize::MAX,
        offset,
        offset,
        &[],
        None,
        Some(handle),
    )?;
    let rendered = transformer.get_agent_representation();
    write_structured_view_output(
        &args.file,
        view_id,
        offset,
        data.len() as u64,
        file_size,
        "output",
        rendered,
        args.format,
        out,
    )?;
    out.flush()?;
    Ok(0)
}

fn write_plugins_human(
    plugin_manager: &PluginManager,
    specs: &[PluginToolSpec],
    warnings: &[PluginLoadWarning],
    out: &mut impl Write,
) -> Result<(), CliError> {
    writeln!(out, "Views & Plugins ({}):", plugin_manager.descriptors.len())?;
    for desc in &plugin_manager.descriptors {
        let kind = if desc.is_builtin { "builtin" } else { "plugin" };
        writeln!(out, "  [{}] {} — {} ({})", kind, desc.id, desc.name, desc.description)?;
    }
    if !specs.is_empty() {
        writeln!(out, "\nPlugin Tools ({}):", specs.len())?;
        for spec in specs {
            let req = if spec.required_args.is_empty() {
                String::new()
            } else {
                format!(" [required: {}]", spec.required_args.join(", "))
            };
            writeln!(out, "  {}.{} — {}{}", spec.plugin_id, spec.tool_name, spec.description, req)?;
        }
    }
    if !warnings.is_empty() {
        writeln!(out, "\nWarnings ({}):", warnings.len())?;
        for w in warnings {
            writeln!(out, "  {}: {}", w.path.display(), w.message)?;
        }
    }
    Ok(())
}

fn write_plugin_tools_toon_section(w: &mut ToonWriter<'_>, specs: &[PluginToolSpec]) {
    if specs.is_empty() {
        w.write_empty_array_field("tools");
        return;
    }
    w.write_table_header(
        "tools",
        specs.len(),
        &["plugin_id", "tool_name", "required_args", "description"],
    );
    for spec in specs {
        let req = if spec.required_args.is_empty() {
            "-".to_string()
        } else {
            spec.required_args.join(",")
        };
        w.push_raw("  ");
        w.write_cell_str(&spec.plugin_id);
        w.push_char('\t');
        w.write_cell_str(&spec.tool_name);
        w.push_char('\t');
        w.write_cell_str(&req);
        w.push_char('\t');
        w.write_cell_str(&spec.description);
        w.push_char('\n');
    }
}

fn write_plugins_toon(
    plugin_manager: &PluginManager,
    specs: &[PluginToolSpec],
    warnings: &[PluginLoadWarning],
    out: &mut impl Write,
) -> Result<(), CliError> {
    let mut buf = String::with_capacity(CLI_OUTPUT_INIT_CAP);
    {
        let mut w = ToonWriter::new(&mut buf);
        if plugin_manager.descriptors.is_empty() {
            w.write_empty_array_field("plugins");
        } else {
            w.write_table_header(
                "plugins",
                plugin_manager.descriptors.len(),
                &["id", "name", "builtin", "description"],
            );
            for desc in &plugin_manager.descriptors {
                w.push_raw("  ");
                w.write_cell_str(&desc.id);
                w.push_char('\t');
                w.write_cell_str(&desc.name);
                w.push_char('\t');
                w.write_cell_bool(desc.is_builtin);
                w.push_char('\t');
                w.write_cell_str(&desc.description);
                w.push_char('\n');
            }
        }
        write_plugin_tools_toon_section(&mut w, specs);
        if warnings.is_empty() {
            w.write_empty_array_field("warnings");
        } else {
            w.write_table_header("warnings", warnings.len(), &["path", "message"]);
            for warn in warnings {
                w.push_raw("  ");
                w.write_cell_str(&warn.path.to_string_lossy());
                w.push_char('\t');
                w.write_cell_str(&warn.message);
                w.push_char('\n');
            }
        }
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_plugins_json(
    plugin_manager: &PluginManager,
    specs: &[PluginToolSpec],
    warnings: &[PluginLoadWarning],
    out: &mut impl Write,
) -> Result<(), CliError> {
    let plugins_json: Vec<serde_json::Value> = plugin_manager
        .descriptors
        .iter()
        .map(|d| {
            serde_json::json!({
                "id": d.id,
                "name": d.name,
                "description": d.description,
                "builtin": d.is_builtin,
                "path": d.file_path.to_string_lossy(),
            })
        })
        .collect();
    let tools_json: Vec<serde_json::Value> = specs
        .iter()
        .map(|s| {
            serde_json::json!({
                "plugin_id": s.plugin_id,
                "view_id": s.view_id,
                "tool_name": s.tool_name,
                "description": s.description,
                "required_args": s.required_args,
                "input_schema": s.plugin_input_schema,
            })
        })
        .collect();
    let warnings_json: Vec<serde_json::Value> = warnings
        .iter()
        .map(|w| {
            serde_json::json!({
                "path": w.path.to_string_lossy(),
                "message": w.message,
            })
        })
        .collect();
    let obj = serde_json::json!({
        "plugins": plugins_json,
        "tools": tools_json,
        "warnings": warnings_json,
    });
    writeln!(out, "{}", obj)?;
    Ok(())
}

/// Lists built-in views, dynamically loaded C-ABI plugins, exported tools, and load warnings.
pub fn run_plugins_command(
    args: &PluginsArgs,
    plugin_manager: &PluginManager,
    warnings: &[PluginLoadWarning],
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let specs = plugin_manager.all_plugin_tool_specs();
    match args.format {
        OutputFormat::Human => write_plugins_human(plugin_manager, &specs, warnings, out)?,
        OutputFormat::Toon => write_plugins_toon(plugin_manager, &specs, warnings, out)?,
        OutputFormat::Json => write_plugins_json(plugin_manager, &specs, warnings, out)?,
    }
    out.flush()?;
    Ok(0)
}

fn parse_cli_tool_args(
    args: &PluginToolArgs,
    spec: Option<&crate::plugin_tools::PluginToolSpec>,
) -> Result<ToolArgsMap, CliError> {
    let mut map = match args.args_json.as_deref() {
        Some(raw) => {
            let val: serde_json::Value = serde_json::from_str(raw)
                .map_err(|e| CliError::usage(format!("invalid --args-json: {}", e)))?;
            match val {
                serde_json::Value::Object(m) => m,
                _ => return Err(CliError::usage("--args-json must be a JSON object")),
            }
        }
        None => serde_json::Map::new(),
    };

    for pair in &args.args {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(CliError::usage(format!(
                "invalid --arg '{}': expected KEY=VALUE",
                pair
            )));
        };
        if k.trim().is_empty() {
            return Err(CliError::usage(format!(
                "invalid --arg '{}': key cannot be empty",
                pair
            )));
        }
        let key = k.trim();
        let strict_string = spec
            .is_some_and(|sp| crate::plugin_tools::plugin_property_is_strict_string(sp, key));
        let parsed_val = if strict_string {
            serde_json::Value::String(v.to_string())
        } else {
            serde_json::from_str::<serde_json::Value>(v)
                .unwrap_or_else(|_| serde_json::Value::String(v.to_string()))
        };
        map.insert(key.to_string(), parsed_val);
    }

    if let Some(sp) = spec {
        for routing_key in ["offset", "length", "slot_id"] {
            if map.contains_key(routing_key)
                && !crate::plugin_tools::plugin_declares_property(sp, routing_key)
            {
                return Err(CliError::usage(format!(
                    "CLI plugin argument '{}' is a host routing option; use --offset / --length flags instead",
                    routing_key
                )));
            }
        }
    }

    Ok(ToolArgsMap::from_map(map))
}

/// Invokes a loaded C-ABI plugin tool on a bounded slice (or statelessly when `slice_policy == None`).
pub fn run_plugin_tool_command(
    args: &PluginToolArgs,
    backing_config: &BackingConfig,
    plugin_manager: &PluginManager,
    configured_max_read_bytes: usize,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let Some(matched_spec) = plugin_manager.all_plugin_tool_specs().into_iter().find(|sp| {
        (sp.plugin_id == args.plugin_or_view || sp.view_id == args.plugin_or_view)
            && sp.tool_name == args.tool
    }) else {
        return Err(CliError::usage(format!(
            "plugin or view '{}' does not export tool '{}'",
            args.plugin_or_view, args.tool
        )));
    };
    let policy = matched_spec.slice_policy;
    let tool_args = parse_cli_tool_args(args, Some(&matched_spec))?;

    let result = if policy == crate::plugin_tools::PluginSlicePolicy::None {
        if args.file.is_some() || args.offset.is_some() || args.length.is_some() {
            return Err(CliError::usage(format!(
                "stateless plugin tool '{}.{}' does not accept <FILE>, --offset, or --length",
                args.plugin_or_view, args.tool
            )));
        }
        plugin_manager
            .invoke_plugin_tool_for_view_on_slice_with_source(
                &args.plugin_or_view,
                &args.tool,
                &[],
                0,
                &tool_args,
                None,
                false,
            )
            .map_err(CliError::runtime)?
    } else {
        run_plugin_tool_on_file(args, policy, backing_config, plugin_manager, configured_max_read_bytes, &tool_args)?
    };

    write_plugin_tool_output(&result, args.format, out)?;
    out.flush()?;
    Ok(0)
}

fn run_plugin_tool_on_file(
    args: &PluginToolArgs,
    policy: crate::plugin_tools::PluginSlicePolicy,
    backing_config: &BackingConfig,
    plugin_manager: &PluginManager,
    configured_max_read_bytes: usize,
    tool_args: &ToolArgsMap,
) -> Result<String, CliError> {
    let Some(file_path) = args.file.as_deref() else {
        return Err(CliError::usage(format!(
            "plugin tool '{}.{}' requires a target <FILE> argument",
            args.plugin_or_view, args.tool
        )));
    };
    let offset = match args.offset.as_deref() {
        Some(raw) => parse_cli_offset("--offset", raw)?,
        None => 0,
    };
    let (default_len, ceiling) =
        crate::plugin_tools::resolve_plugin_slice_bounds(configured_max_read_bytes, policy);
    let explicit_range = args.length.is_some();
    let requested_len = match args.length.as_deref() {
        Some(raw) => {
            let parsed = parse_cli_offset("--length", raw)?;
            if parsed > ceiling as u64 {
                return Err(CliError::usage(format!(
                    "--length {} exceeds ceiling {} bytes",
                    parsed, ceiling
                )));
            }
            parsed as usize
        }
        None if policy == crate::plugin_tools::PluginSlicePolicy::FileHead
            && args.offset.is_none() =>
        {
            crate::plugin_tools::DEFAULT_SOURCE_FILE_HEAD_PRE_READ_BYTES.min(default_len)
        }
        None => default_len,
    };
    let backing = FileBacking::open(file_path, backing_config)?;
    let handle = backing.read_handle();
    let slice_len = handle
        .file_size()
        .saturating_sub(offset)
        .min(requested_len as u64) as usize;
    let data = read_bounded_slice(&handle, offset, slice_len)?;

    plugin_manager
        .invoke_plugin_tool_for_view_on_slice_with_source(
            &args.plugin_or_view,
            &args.tool,
            &data,
            offset,
            tool_args,
            Some(&handle),
            explicit_range,
        )
        .map_err(CliError::runtime)
}

fn write_plugin_tool_output(
    raw: &str,
    format: OutputFormat,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let parsed_json = serde_json::from_str::<serde_json::Value>(raw).ok();
    match (format, parsed_json) {
        (OutputFormat::Human, Some(val)) => {
            let pretty = serde_json::to_string_pretty(&val)
                .map_err(|e| CliError::runtime(e.to_string()))?;
            out.write_all(pretty.as_bytes())?;
            out.write_all(b"\n")?;
        }
        (OutputFormat::Toon, Some(val)) => {
            let mut buf = String::with_capacity(raw.len());
            let mut w = ToonWriter::new(&mut buf);
            w.write_json_value(&val);
            out.write_all(buf.as_bytes())?;
            if !buf.ends_with('\n') {
                out.write_all(b"\n")?;
            }
        }
        _ => {
            out.write_all(raw.as_bytes())?;
            if !raw.ends_with('\n') {
                out.write_all(b"\n")?;
            }
        }
    }
    Ok(())
}

/// Executes `hexing-unit config <init|path|show>`.
///
/// `init` and `path` never load or parse the existing config file so users can always
/// inspect the config path or recover a broken config with `config init --force`.
pub fn run_config_command(
    sub: &ConfigSubcommand,
    explicit_config: Option<&Path>,
    overrides: &CliConfigOverrides,
    env_fn: impl Fn(&str) -> Option<String>,
    exe_path: Option<&Path>,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    match sub {
        ConfigSubcommand::Path => {
            let resolved = explicit_config
                .map(Path::to_path_buf)
                .or_else(|| AppConfig::default_config_path_with_env(&env_fn))
                .ok_or_else(|| {
                    CliError::runtime(
                        "could not resolve default config path (neither XDG_CONFIG_HOME nor HOME is set; pass --config PATH)",
                    )
                })?;
            writeln!(out, "{}", resolved.display())?;
            out.flush()?;
            Ok(0)
        }
        ConfigSubcommand::Init { path, force } => {
            let dest = path
                .clone()
                .or_else(|| explicit_config.map(Path::to_path_buf))
                .or_else(|| AppConfig::default_config_path_with_env(&env_fn))
                .ok_or_else(|| {
                    CliError::runtime(
                        "could not resolve destination config path (pass an explicit PATH or set HOME/XDG_CONFIG_HOME)",
                    )
                })?;
            let written = export_default_config(&dest, *force)?;
            writeln!(out, "Exported default config to {}", written.display())?;
            out.flush()?;
            Ok(0)
        }
        ConfigSubcommand::Show => {
            let (cfg, source) = AppConfig::load_with_env_and_exe(explicit_config, overrides, env_fn, exe_path)?;
            let rendered = render_effective_config_toml(&cfg, source.as_deref())?;
            out.write_all(rendered.as_bytes())?;
            out.flush()?;
            Ok(0)
        }
    }
}
