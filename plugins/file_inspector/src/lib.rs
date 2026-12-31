//! `plugin.file_inspector` — Front-door reverse-engineering triage plugin for `hexing-unit`.
//!
//! Provides 3-modality (TUI / CLI / Pure-TOON MCP) binary inspection over pure byte slices:
//! magic/MIME sniffing, phased ELF/PE/Mach-O/archive parsing, bidirectional VA <-> file-offset
//! translation, gap-free sliding-window Shannon entropy + crypto constant detection, and
//! multi-encoding (ASCII / UTF-16LE / UTF-16BE) section-tagged string extraction.

pub mod container;
pub mod container_source;
mod container_source_pe_macho;
pub mod entropy;
pub mod macho_ar;
pub mod magic;
pub mod strings;
pub mod strings_stream;
pub mod va_map;
pub mod view;

use hexing_plugin_sdk::text::parse_offset_or_size;
use hexing_plugin_sdk::{
    ByteSource, HexingPlugin, PluginManifestSpec, ToolContext, TransformContext, export_plugin,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::container::{ContainerInfo, MAX_SYMBOLS, ParseOptions, SectionEntry, SegmentEntry};
use crate::container_source::parse_container_from_source;
use crate::entropy::{
    DEFAULT_ANOMALY_THRESHOLD, DEFAULT_ENTROPY_WINDOW, DEFAULT_MAX_WINDOWS, MAX_ENTROPY_VALUE,
    MAX_ENTROPY_WINDOW, MAX_ENTROPY_WINDOWS, MIN_ENTROPY_WINDOW, analyze_entropy_from_source,
    analyze_entropy_from_source_capped,
};
use crate::magic::{MagicDetection, detect_magic};
use crate::strings::{
    DEFAULT_MAX_STRINGS, DEFAULT_MIN_STRING_LEN, MAX_MIN_STRING_LEN, MAX_STRINGS_LIMIT,
    MIN_STRING_LEN_FLOOR, StringEncoding,
};
use crate::strings_stream::{extract_strings_from_source, extract_strings_from_source_capped};
use crate::va_map::{file_offset_to_va, va_to_file_offset};
use crate::view::{FILE_INSPECTOR_PANES, InspectorViewportState, VIEW_COLS};

pub const PLUGIN_ID: &str = "plugin.file_inspector";
pub const PLUGIN_NAME: &str = "File Inspector";
pub const PLUGIN_DESCRIPTION: &str = "Front-door binary RE triage: magic/MIME, ELF/PE/Mach-O headers & sections, VA<->offset mapping, sliding-window entropy + crypto constants, and multi-encoding strings.";

const MAX_INSPECT_SLICE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_SECTIONS_SYMBOLS: usize = 64;
const INSPECT_ENTROPY_WINDOWS: usize = 64;
const INSPECT_SAMPLE_STRINGS: usize = 32;
const MAGIC_SOURCE_PROBE_LEN: usize = 4096;
const INSPECT_ENTROPY_SCAN_CAP: u64 = 8 * 1024 * 1024;
const INSPECT_STRINGS_SCAN_CAP: u64 = 4 * 1024 * 1024;

const MCP_TOOL_JSON_SCHEMA: &str = r#"{
  "tools": [
    {
      "name": "inspect",
      "description": "One-shot RE triage summary: magic/MIME, ELF/PE/Mach-O arch/bits/endian/entry/hardening, entropy summary, crypto constant hits, and string counts.",
      "human_hint": "Fast front-door triage of any binary or file",
      "agent_hint": "Call first on an unknown binary to get format, arch, entry point, mitigations, entropy anomalies, and crypto hits in one call.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "additionalProperties": false,
        "properties": {}
      }
    },
    {
      "name": "sections",
      "description": "Detailed container sections (with per-section Shannon entropy), segments, imports, exports, and archive members.",
      "human_hint": "List ELF/PE/Mach-O sections, segments, imports, and exports",
      "agent_hint": "Use to locate .text/.rodata/.data/high-entropy sections and imported/exported symbols.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "include_symbols": {
            "type": "boolean",
            "description": "Include imports and exports lists (default true)"
          },
          "max_symbols": {
            "type": "integer",
            "minimum": 1,
            "maximum": 512,
            "description": "Maximum imports and exports returned (1..=512, default 64)"
          }
        }
      }
    },
    {
      "name": "va_to_offset",
      "description": "Bidirectional Virtual Address <-> file offset translator across ELF PT_LOAD segments, PE sections/headers (with RVA support), and Mach-O segments.",
      "human_hint": "Translate VA/RVA to file offset or file offset to VA",
      "agent_hint": "Pass exactly one of 'va' or 'file_offset' (decimal integer or 0xHEX string) to jump between debugger/disassembler addresses and raw file offsets.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "va": {
            "type": ["integer", "string"],
            "minimum": 0,
            "description": "Virtual Address (or PE RVA) to translate to a file offset (non-negative integer or 0xHEX string)"
          },
          "file_offset": {
            "type": ["integer", "string"],
            "minimum": 0,
            "description": "File offset to translate to a Virtual Address (non-negative integer or 0xHEX string)"
          }
        }
      }
    },
    {
      "name": "entropy",
      "description": "Gap-free sliding-window Shannon entropy profile with coalesced high-entropy anomaly regions and known crypto constant scanner (AES, SHA-256, SHA-1, MD5, ChaCha20, CRC32).",
      "human_hint": "Find packed/encrypted blobs and cryptographic constant tables",
      "agent_hint": "Scans 100% of the slice with zero blind spots; returns coalesced high-entropy anomalies[] and exact crypto_constants[] offsets.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "window_size": {
            "type": "integer",
            "minimum": 64,
            "maximum": 65536,
            "description": "Entropy block size in bytes (64..=65536, default 1024)"
          },
          "max_windows": {
            "type": "integer",
            "minimum": 1,
            "maximum": 512,
            "description": "Maximum peak-aggregated windows returned (1..=512, default 32)"
          },
          "anomaly_threshold": {
            "type": "number",
            "minimum": 0.0,
            "maximum": 8.0,
            "description": "Shannon entropy threshold for flagging anomalies (0.0..=8.0, default 7.2)"
          }
        }
      }
    },
    {
      "name": "strings",
      "description": "Multi-encoding (ASCII, UTF-16LE, UTF-16BE) bounded string extractor with section tagging, VA annotation, substring filter, and Bidi/control sanitization.",
      "human_hint": "Extract ASCII and UTF-16 strings with section and VA annotations",
      "agent_hint": "Use optional 'filter' (case-insensitive substring) and 'encoding' ('all'|'ascii'|'utf16le'|'utf16be') to pinpoint strings quickly.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "encoding": {
            "type": "string",
            "enum": ["all", "ascii", "utf16le", "utf16be"],
            "description": "String encoding to scan (default 'all')"
          },
          "min_len": {
            "type": "integer",
            "minimum": 2,
            "maximum": 128,
            "description": "Minimum printable character length (2..=128, default 4)"
          },
          "max_strings": {
            "type": "integer",
            "minimum": 1,
            "maximum": 500,
            "description": "Maximum strings returned (1..=500, default 100)"
          },
          "filter": {
            "type": "string",
            "description": "Optional case-insensitive substring filter"
          }
        }
      }
    }
  ]
}"#;

#[derive(Default)]
pub struct FileInspectorPlugin {
    view: InspectorViewportState,
}

impl HexingPlugin for FileInspectorPlugin {
    fn manifest() -> PluginManifestSpec {
        PluginManifestSpec {
            id: PLUGIN_ID,
            name: PLUGIN_NAME,
            description: PLUGIN_DESCRIPTION,
            panes: FILE_INSPECTOR_PANES,
            mcp_tool_json_schema: MCP_TOOL_JSON_SCHEMA,
        }
    }

    fn calculate_cols(&self, _total_width: usize) -> usize {
        VIEW_COLS
    }

    fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        let bounded = &ctx.bytes[..ctx.bytes.len().min(MAX_INSPECT_SLICE_BYTES)];
        let bounded_ctx = TransformContext {
            bytes: bounded,
            ..ctx
        };
        self.view.transform(bounded_ctx);
        Ok(())
    }

    fn line_count(&self) -> usize {
        self.view.line_count()
    }

    fn get_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.view.get_pane_line(pane_idx, line_idx)
    }

    fn get_agent_representation(&self) -> &str {
        self.view.get_agent_representation()
    }

    fn invoke_tool(&self, ctx: ToolContext<'_>) -> Result<String, String> {
        if ctx.bytes.len() > MAX_INSPECT_SLICE_BYTES {
            return Err(format!(
                "input slice ({} bytes) exceeds plugin safety ceiling ({} bytes)",
                ctx.bytes.len(),
                MAX_INSPECT_SLICE_BYTES
            ));
        }
        let args = parse_args_object(ctx.args_json)?;
        match ctx.tool_name {
            "inspect" => run_inspect(&ctx, &args),
            "sections" => run_sections(&ctx, &args),
            "va_to_offset" => run_va_to_offset(&ctx, &args),
            "entropy" => run_entropy(&ctx, &args),
            "strings" => run_strings(&ctx, &args),
            other => Err(format!("unknown tool '{}' on {}", other, PLUGIN_ID)),
        }
    }
}

export_plugin!(FileInspectorPlugin);

// ---------------------------------------------------------------------------
// Tool Output DTOs (preserving semantic field order, uniform tabular rows)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct InspectContainerSummary {
    kind: &'static str,
    arch: Option<String>,
    bits: Option<u8>,
    endian: Option<&'static str>,
    file_type: Option<String>,
    entry_point: Option<String>,
    image_base: Option<String>,
    is_pie: Option<bool>,
    nx: Option<bool>,
    relro: Option<&'static str>,
    aslr: Option<bool>,
    is_stripped: Option<bool>,
    interpreter: Option<String>,
    section_count: usize,
    segment_count: usize,
    import_count: usize,
    export_count: usize,
    parse_warning: Option<String>,
}

#[derive(Serialize)]
struct InspectEntropySummary {
    overall: f64,
    classification: &'static str,
    high_entropy_blocks: usize,
    total_blocks_scanned: usize,
    anomaly_count: usize,
    anomalies_truncated: bool,
}

#[derive(Serialize)]
struct InspectResponse {
    format: &'static str,
    mime: &'static str,
    slice_offset: String,
    slice_bytes: usize,
    file_size: u64,
    container: InspectContainerSummary,
    entropy: InspectEntropySummary,
    crypto_hit_count: usize,
    crypto_hit_names: Vec<&'static str>,
    string_sample_count: usize,
    strings_truncated: bool,
}

#[derive(Serialize)]
struct SectionsResponse {
    format: &'static str,
    container_kind: &'static str,
    slice_offset: String,
    slice_bytes: usize,
    file_size: u64,
    parse_warning: Option<String>,
    sections_truncated: bool,
    segments_truncated: bool,
    imports_truncated: bool,
    exports_truncated: bool,
    sections: Vec<SectionEntry>,
    segments: Vec<SegmentEntry>,
    imports: Vec<String>,
    exports: Vec<String>,
    archive_members: Vec<String>,
}

// ---------------------------------------------------------------------------
// Tool Implementations & Strict Argument Parsing
// ---------------------------------------------------------------------------

fn parse_args_object(args_json: &str) -> Result<Map<String, Value>, String> {
    let trimmed = args_json.trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON arguments: {}", e))?;
    match val {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(Map::new()),
        _ => Err("tool arguments must be a JSON object".to_string()),
    }
}

fn reject_unknown_keys(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unexpected argument '{}'", key));
        }
    }
    Ok(())
}

fn parse_opt_bool(args: &Map<String, Value>, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("argument '{}' must be a boolean", key)),
    }
}

fn parse_opt_usize_range(
    args: &Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let Some(val) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(default);
    };
    let n = val
        .as_u64()
        .ok_or_else(|| format!("argument '{}' must be a non-negative integer", key))?;
    let n_usize = usize::try_from(n).map_err(|_| format!("argument '{}' is too large", key))?;
    if n_usize < min || n_usize > max {
        return Err(format!(
            "argument '{}' ({}) must be in range {}..={}",
            key, n_usize, min, max
        ));
    }
    Ok(n_usize)
}

fn parse_opt_f64_range(
    args: &Map<String, Value>,
    key: &str,
    default: f64,
    min: f64,
    max: f64,
) -> Result<f64, String> {
    let Some(val) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(default);
    };
    let n = val
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("argument '{}' must be a finite number", key))?;
    if n < min || n > max {
        return Err(format!(
            "argument '{}' ({}) must be in range {}..={}",
            key, n, min, max
        ));
    }
    Ok(n)
}

fn parse_opt_u64_addr(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("argument '{}' must be a non-negative integer or hex string", key)),
        Some(Value::String(s)) => parse_offset_or_size(s)
            .map(Some)
            .map_err(|e| format!("invalid argument '{}': {}", key, e)),
        Some(_) => Err(format!("argument '{}' must be an integer or 0xHEX string", key)),
    }
}

fn to_json_string<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| format!("failed to serialize tool response: {}", e))
}

fn detect_magic_with_source(source: ByteSource<'_>, bytes: &[u8], offset: u64) -> MagicDetection {
    if offset == 0 || !source.is_available() {
        return detect_magic(bytes);
    }
    if let Ok(head) = source.read_vec_at(0, MAGIC_SOURCE_PROBE_LEN, MAGIC_SOURCE_PROBE_LEN) {
        return detect_magic(&head);
    }
    detect_magic(bytes)
}

fn effective_file_size(ctx: &ToolContext<'_>) -> u64 {
    if ctx.source.is_available() {
        ctx.source.total_len()
    } else {
        ctx.bytes.len() as u64
    }
}

fn effective_container_base(ctx: &ToolContext<'_>) -> u64 {
    if ctx.source.is_available() {
        0
    } else {
        ctx.offset
    }
}

fn run_inspect(ctx: &ToolContext<'_>, args: &Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &[])?;
    let magic = detect_magic_with_source(ctx.source, ctx.bytes, ctx.offset);
    let container = parse_container_from_source(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        ParseOptions::INSPECT_SUMMARY,
    );
    let ent = analyze_entropy_from_source_capped(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        DEFAULT_ENTROPY_WINDOW,
        INSPECT_ENTROPY_WINDOWS,
        DEFAULT_ANOMALY_THRESHOLD,
        INSPECT_ENTROPY_SCAN_CAP,
    );
    let container_base = effective_container_base(ctx);
    let str_rep = extract_strings_from_source_capped(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        &container,
        container_base,
        StringEncoding::All,
        DEFAULT_MIN_STRING_LEN,
        INSPECT_SAMPLE_STRINGS,
        None,
        INSPECT_STRINGS_SCAN_CAP,
    );

    let mut crypto_names: Vec<&'static str> = Vec::new();
    for hit in &ent.crypto_constants {
        if !crypto_names.contains(&hit.name) {
            crypto_names.push(hit.name);
        }
    }

    let response = InspectResponse {
        format: magic.format,
        mime: magic.mime,
        slice_offset: format!("0x{:x}", ctx.offset),
        slice_bytes: ent.slice_bytes,
        file_size: effective_file_size(ctx),
        container: summarize_container(&container),
        entropy: InspectEntropySummary {
            overall: ent.overall_entropy,
            classification: ent.classification,
            high_entropy_blocks: ent.high_entropy_blocks,
            total_blocks_scanned: ent.total_blocks_scanned,
            anomaly_count: ent.anomalies.len(),
            anomalies_truncated: ent.anomalies_truncated,
        },
        crypto_hit_count: ent.crypto_constants.len(),
        crypto_hit_names: crypto_names,
        string_sample_count: str_rep.count,
        strings_truncated: str_rep.truncated,
    };
    to_json_string(&response)
}

fn summarize_container(c: &ContainerInfo) -> InspectContainerSummary {
    InspectContainerSummary {
        kind: c.kind.as_str(),
        arch: c.arch.clone(),
        bits: c.bits,
        endian: c.endian,
        file_type: c.file_type.clone(),
        entry_point: c.entry_point.clone(),
        image_base: c.image_base.map(|b| format!("0x{:x}", b)),
        is_pie: c.is_pie,
        nx: c.nx,
        relro: c.relro,
        aslr: c.aslr,
        is_stripped: c.is_stripped,
        interpreter: c.interpreter.clone(),
        section_count: c.sections.len(),
        segment_count: c.segments.len(),
        import_count: c.imports.len(),
        export_count: c.exports.len(),
        parse_warning: c.parse_warning.clone(),
    }
}

fn run_sections(ctx: &ToolContext<'_>, args: &Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &["include_symbols", "max_symbols"])?;
    let include_symbols = parse_opt_bool(args, "include_symbols", true)?;
    let max_symbols = parse_opt_usize_range(
        args,
        "max_symbols",
        DEFAULT_MAX_SECTIONS_SYMBOLS,
        1,
        MAX_SYMBOLS,
    )?;

    let magic = detect_magic_with_source(ctx.source, ctx.bytes, ctx.offset);
    let opts = ParseOptions {
        compute_section_entropy: true,
        parse_symbols: include_symbols,
        ..ParseOptions::FULL
    };
    let mut c = parse_container_from_source(ctx.source, ctx.bytes, ctx.offset, opts);
    let (imports, imports_truncated) = if include_symbols {
        let trunc = c.imports_truncated || c.imports.len() > max_symbols;
        c.imports.truncate(max_symbols);
        (c.imports, trunc)
    } else {
        (Vec::new(), false)
    };
    let (exports, exports_truncated) = if include_symbols {
        let trunc = c.exports_truncated || c.exports.len() > max_symbols;
        c.exports.truncate(max_symbols);
        (c.exports, trunc)
    } else {
        (Vec::new(), false)
    };

    let response = SectionsResponse {
        format: magic.format,
        container_kind: c.kind.as_str(),
        slice_offset: format!("0x{:x}", ctx.offset),
        slice_bytes: ctx.bytes.len(),
        file_size: effective_file_size(ctx),
        parse_warning: c.parse_warning,
        sections_truncated: c.sections_truncated,
        segments_truncated: c.segments_truncated,
        imports_truncated,
        exports_truncated,
        sections: c.sections,
        segments: c.segments,
        imports,
        exports,
        archive_members: c.archive_members,
    };
    to_json_string(&response)
}

fn run_va_to_offset(ctx: &ToolContext<'_>, args: &Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &["va", "file_offset"])?;
    let va_opt = parse_opt_u64_addr(args, "va")?;
    let off_opt = parse_opt_u64_addr(args, "file_offset")?;
    let container = parse_container_from_source(ctx.source, ctx.bytes, ctx.offset, ParseOptions::LAYOUT_ONLY);
    let base = effective_container_base(ctx);
    match (va_opt, off_opt) {
        (Some(va), None) => to_json_string(&va_to_file_offset(&container, va, base)),
        (None, Some(file_off)) => to_json_string(&file_offset_to_va(&container, file_off, base)),
        (Some(_), Some(_)) => {
            Err("provide exactly one of 'va' or 'file_offset', not both".to_string())
        }
        (None, None) => Err("missing required argument: provide either 'va' or 'file_offset'".to_string()),
    }
}

fn run_entropy(ctx: &ToolContext<'_>, args: &Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &["window_size", "max_windows", "anomaly_threshold"])?;
    let window_size = parse_opt_usize_range(
        args,
        "window_size",
        DEFAULT_ENTROPY_WINDOW,
        MIN_ENTROPY_WINDOW,
        MAX_ENTROPY_WINDOW,
    )?;
    let max_windows = parse_opt_usize_range(
        args,
        "max_windows",
        DEFAULT_MAX_WINDOWS,
        1,
        MAX_ENTROPY_WINDOWS,
    )?;
    let threshold = parse_opt_f64_range(
        args,
        "anomaly_threshold",
        DEFAULT_ANOMALY_THRESHOLD,
        0.0,
        MAX_ENTROPY_VALUE,
    )?;
    let report = analyze_entropy_from_source(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        window_size,
        max_windows,
        threshold,
    );
    to_json_string(&report)
}

fn run_strings(ctx: &ToolContext<'_>, args: &Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &["encoding", "min_len", "max_strings", "filter"])?;
    let encoding = match args.get("encoding") {
        None | Some(Value::Null) => StringEncoding::All,
        Some(Value::String(s)) => StringEncoding::parse(s)?,
        Some(_) => return Err("argument 'encoding' must be a string".to_string()),
    };
    let min_len = parse_opt_usize_range(
        args,
        "min_len",
        DEFAULT_MIN_STRING_LEN,
        MIN_STRING_LEN_FLOOR,
        MAX_MIN_STRING_LEN,
    )?;
    let max_strings = parse_opt_usize_range(
        args,
        "max_strings",
        DEFAULT_MAX_STRINGS,
        1,
        MAX_STRINGS_LIMIT,
    )?;
    let filter = match args.get("filter") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err("argument 'filter' must be a string".to_string()),
    };
    let container = parse_container_from_source(ctx.source, ctx.bytes, ctx.offset, ParseOptions::LAYOUT_ONLY);
    let container_base = effective_container_base(ctx);
    let report = extract_strings_from_source(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        &container,
        container_base,
        encoding,
        min_len,
        max_strings,
        filter,
    );
    to_json_string(&report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_tool(plugin: &FileInspectorPlugin, bytes: &[u8], offset: u64, tool_name: &str, args_json: &str) -> Result<String, String> {
        plugin.invoke_tool(ToolContext {
            bytes,
            offset,
            tool_name,
            args_json,
            source: ByteSource::empty(),
        })
    }

    fn synthetic_pe64_bytes() -> Vec<u8> {
        let mut buf = vec![0u8; 0x600];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        buf[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        buf[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        buf[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes());
        buf[0x96..0x98].copy_from_slice(&0x0022u16.to_le_bytes());
        buf[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
        buf[0xA8..0xAC].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[0xB0..0xB8].copy_from_slice(&0x0001_4000_0000_u64.to_le_bytes());
        buf[0xD4..0xD8].copy_from_slice(&0x200u32.to_le_bytes());
        buf[0xDE..0xE0].copy_from_slice(&0x0140u16.to_le_bytes());
        let s0 = 0x188;
        buf[s0..s0 + 5].copy_from_slice(b".text");
        buf[s0 + 8..s0 + 12].copy_from_slice(&0x400u32.to_le_bytes());
        buf[s0 + 12..s0 + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[s0 + 16..s0 + 20].copy_from_slice(&0x200u32.to_le_bytes());
        buf[s0 + 20..s0 + 24].copy_from_slice(&0x200u32.to_le_bytes());
        buf[s0 + 36..s0 + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        let s1 = s0 + 40;
        buf[s1..s1 + 4].copy_from_slice(b".bss");
        buf[s1 + 8..s1 + 12].copy_from_slice(&0x200u32.to_le_bytes());
        buf[s1 + 12..s1 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        buf[s1 + 16..s1 + 20].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfRawData > 0 but PointerToRawData == 0 -> unbacked!
        buf[s1 + 36..s1 + 40].copy_from_slice(&0xC000_0080u32.to_le_bytes());
        buf[0x200..0x210].copy_from_slice(b"\x90\x90\x90\x90hello_pe_str");
        buf
    }

    fn synthetic_fat_macho64_bytes() -> Vec<u8> {
        let mut buf = vec![0u8; 0x2000];
        // FAT_MAGIC (BE) + 1 arch at file offset 0x1000, size 0x1000
        buf[0..4].copy_from_slice(&0xCAFE_BABEu32.to_be_bytes());
        buf[4..8].copy_from_slice(&1u32.to_be_bytes());
        buf[8..12].copy_from_slice(&0x0100_000Cu32.to_be_bytes()); // CPU_TYPE_ARM64
        buf[16..20].copy_from_slice(&0x1000u32.to_be_bytes()); // arch.offset
        buf[20..24].copy_from_slice(&0x1000u32.to_be_bytes()); // arch.size
        // Thin Mach-O 64 LE at 0x1000 with 1 LC_SEGMENT_64 (__TEXT vmaddr=0x1_0000_0000, fileoff=0, filesize=0x400)
        let m = 0x1000;
        buf[m..m + 4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
        buf[m + 4..m + 8].copy_from_slice(&0x0100_000Cu32.to_le_bytes());
        buf[m + 12..m + 16].copy_from_slice(&2u32.to_le_bytes()); // MH_EXECUTE
        buf[m + 16..m + 20].copy_from_slice(&1u32.to_le_bytes()); // ncmds = 1
        buf[m + 20..m + 24].copy_from_slice(&72u32.to_le_bytes()); // sizeofcmds
        let lc = m + 32;
        buf[lc..lc + 4].copy_from_slice(&0x19u32.to_le_bytes()); // LC_SEGMENT_64
        buf[lc + 4..lc + 8].copy_from_slice(&72u32.to_le_bytes());
        buf[lc + 8..lc + 14].copy_from_slice(b"__TEXT");
        buf[lc + 24..lc + 32].copy_from_slice(&0x0001_0000_0000u64.to_le_bytes()); // vmaddr
        buf[lc + 32..lc + 40].copy_from_slice(&0x400u64.to_le_bytes()); // vmsize
        buf[lc + 40..lc + 48].copy_from_slice(&0u64.to_le_bytes()); // fileoff (relative to slice!)
        buf[lc + 48..lc + 56].copy_from_slice(&0x400u64.to_le_bytes()); // filesize
        buf[lc + 60..lc + 64].copy_from_slice(&5u32.to_le_bytes()); // initprot RX
        buf
    }

    fn synthetic_elf64_bytes() -> Vec<u8> {
        let mut buf = vec![0u8; 0x2000];
        buf[0..4].copy_from_slice(b"\x7FELF");
        buf[4] = 2; // ELFCLASS64
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        buf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
        buf[24..32].copy_from_slice(&0x401000u64.to_le_bytes()); // e_entry
        buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        buf[40..48].copy_from_slice(&0x1800u64.to_le_bytes()); // e_shoff (> 4096)
        buf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
        buf[60..62].copy_from_slice(&3u16.to_le_bytes()); // e_shnum
        buf[62..64].copy_from_slice(&2u16.to_le_bytes()); // e_shstrndx
        let ph = 64;
        buf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        buf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
        buf[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        buf[ph + 16..ph + 24].copy_from_slice(&0x400000u64.to_le_bytes()); // p_vaddr
        buf[ph + 24..ph + 32].copy_from_slice(&0x400000u64.to_le_bytes()); // p_paddr
        buf[ph + 32..ph + 40].copy_from_slice(&0x1400u64.to_le_bytes()); // p_filesz
        buf[ph + 40..ph + 48].copy_from_slice(&0x1400u64.to_le_bytes()); // p_memsz
        buf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align
        buf[0x1000..0x1004].copy_from_slice(&[0x90, 0x90, 0x90, 0xC3]);
        let shstr = b"\0.text\0.shstrtab\0";
        buf[0x1400..0x1400 + shstr.len()].copy_from_slice(shstr);
        let s1 = 0x1840;
        buf[s1..s1 + 4].copy_from_slice(&1u32.to_le_bytes());
        buf[s1 + 4..s1 + 8].copy_from_slice(&1u32.to_le_bytes()); // SHT_PROGBITS
        buf[s1 + 8..s1 + 16].copy_from_slice(&6u64.to_le_bytes()); // SHF_ALLOC | SHF_EXECINSTR
        buf[s1 + 16..s1 + 24].copy_from_slice(&0x401000u64.to_le_bytes());
        buf[s1 + 24..s1 + 32].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[s1 + 32..s1 + 40].copy_from_slice(&0x10u64.to_le_bytes());
        buf[s1 + 48..s1 + 56].copy_from_slice(&16u64.to_le_bytes());
        let s2 = 0x1880;
        buf[s2..s2 + 4].copy_from_slice(&7u32.to_le_bytes());
        buf[s2 + 4..s2 + 8].copy_from_slice(&3u32.to_le_bytes()); // SHT_STRTAB
        buf[s2 + 24..s2 + 32].copy_from_slice(&0x1400u64.to_le_bytes());
        buf[s2 + 32..s2 + 40].copy_from_slice(&(shstr.len() as u64).to_le_bytes());
        buf[s2 + 48..s2 + 56].copy_from_slice(&1u64.to_le_bytes());
        buf
    }

    #[test]
    fn test_real_elf_full_and_truncated_prefix_inspection() {
        let plugin = FileInspectorPlugin::default();

        // Cross-platform ELF64 full + truncated-prefix inspection (runs on Linux, macOS, Windows)
        let elf = synthetic_elf64_bytes();
        let inspect_json = call_tool(&plugin, &elf, 0, "inspect", "{}").unwrap();
        let v: Value = serde_json::from_str(&inspect_json).unwrap();
        assert_eq!(v["format"], "ELF");
        assert_eq!(v["container"]["kind"], "elf");
        assert_eq!(v["container"]["bits"], 64);
        assert!(v["container"]["parse_warning"].is_null());

        let prefix = &elf[..4096];
        let trunc_json = call_tool(&plugin, prefix, 0, "inspect", "{}").unwrap();
        let tv: Value = serde_json::from_str(&trunc_json).unwrap();
        assert_eq!(tv["container"]["kind"], "elf");
        assert!(tv["container"]["segment_count"].as_u64().unwrap() >= 1);
        assert!(tv["container"]["parse_warning"].as_str().is_some());

        let secs_json = call_tool(&plugin, prefix, 0, "sections", "{}").unwrap();
        let sv: Value = serde_json::from_str(&secs_json).unwrap();
        let first_load_va = sv["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["kind"] == "PT_LOAD")
            .unwrap()["va"]
            .as_str()
            .unwrap();
        let map_json = call_tool(
            &plugin,
            prefix,
            0,
            "va_to_offset",
            &format!(r#"{{"va":"{}"}}"#, first_load_va),
        )
        .unwrap();
        let mv: Value = serde_json::from_str(&map_json).unwrap();
        assert_eq!(mv["found"], true);

        // Also inspect the real host executable for platform-native container coverage
        let exe_bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let host_prefix = &exe_bytes[..exe_bytes.len().min(4096)];
        let host_json = call_tool(&plugin, host_prefix, 0, "inspect", "{}").unwrap();
        let hv: Value = serde_json::from_str(&host_json).unwrap();
        assert!(hv["format"].is_string());
        #[cfg(target_os = "linux")]
        {
            assert_eq!(hv["format"], "ELF");
            assert_eq!(hv["container"]["kind"], "elf");
            assert!(hv["container"]["segment_count"].as_u64().unwrap() >= 1);
            assert!(hv["container"]["parse_warning"].as_str().is_some());
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(hv["container"]["kind"], "macho");
        }
        #[cfg(target_os = "windows")]
        {
            assert_eq!(hv["container"]["kind"], "pe");
        }
    }

    #[test]
    fn test_pe64_va_rva_headers_and_unbacked_bss_pointer_zero() {
        let pe = synthetic_pe64_bytes();
        let plugin = FileInspectorPlugin::default();

        let insp: Value =
            serde_json::from_str(&call_tool(&plugin, &pe, 0, "inspect", "{}").unwrap()).unwrap();
        assert_eq!(insp["format"], "PE/COFF");
        assert_eq!(insp["container"]["arch"], "x86_64");
        assert_eq!(insp["container"]["nx"], true);
        assert_eq!(insp["container"]["aslr"], true);

        let va_res: Value = serde_json::from_str(
            &call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"va":"0x140001004"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(va_res["found"], true);
        assert_eq!(va_res["mapped"], "0x204");
        assert_eq!(va_res["section"], ".text");

        let rva_res: Value = serde_json::from_str(
            &call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"va":"0x1004"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(rva_res["found"], true);
        assert_eq!(rva_res["mapped"], "0x204");

        // Unbacked zero-filled tail (VirtualSize 0x400 > SizeOfRawData 0x200) -> found=false
        let tail_res: Value = serde_json::from_str(
            &call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"va":"0x140001250"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(tail_res["found"], false);

        // .bss has PointerToRawData == 0 even with non-zero SizeOfRawData -> unbacked!
        let bss_res: Value = serde_json::from_str(
            &call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"va":"0x140002010"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bss_res["found"], false);

        let rev_res: Value = serde_json::from_str(
            &call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"file_offset":"0x204"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(rev_res["found"], true);
        assert_eq!(rev_res["mapped"], "0x140001004");
    }

    #[test]
    fn test_fat_macho_threads_arch_file_offset_into_va_mapping() {
        let fat = synthetic_fat_macho64_bytes();
        let plugin = FileInspectorPlugin::default();

        let va_res: Value = serde_json::from_str(
            &call_tool(&plugin, &fat, 0, "va_to_offset", r#"{"va":"0x100000100"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(va_res["found"], true);
        assert_eq!(va_res["mapped"], "0x1100");

        let rev_res: Value = serde_json::from_str(
            &call_tool(&plugin, &fat, 0, "va_to_offset", r#"{"file_offset":"0x1100"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(rev_res["found"], true);
        assert_eq!(rev_res["mapped"], "0x100000100");
    }

    #[test]
    fn test_malicious_elf_shnum_and_extended_shnum_bombs_rejected() {
        let mut bomb = vec![0u8; 128];
        bomb[0..4].copy_from_slice(b"\x7FELF");
        bomb[4] = 2;
        bomb[5] = 1;
        bomb[60..62].copy_from_slice(&65000u16.to_le_bytes());
        let plugin = FileInspectorPlugin::default();
        let res: Value =
            serde_json::from_str(&call_tool(&plugin, &bomb, 0, "inspect", "{}").unwrap()).unwrap();
        assert_eq!(res["container"]["kind"], "elf");
        assert!(res["container"]["parse_warning"].as_str().unwrap().contains("safety cap"));

        // Extended e_shnum == 0 with shdr[0].sh_size = 999_999
        let mut ext_bomb = vec![0u8; 256];
        ext_bomb[0..4].copy_from_slice(b"\x7FELF");
        ext_bomb[4] = 2;
        ext_bomb[5] = 1;
        ext_bomb[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff = 64
        ext_bomb[60..62].copy_from_slice(&0u16.to_le_bytes()); // e_shnum = 0 -> check shdr[0].sh_size
        ext_bomb[64 + 32..64 + 40].copy_from_slice(&999_999u64.to_le_bytes());
        let ext_res: Value =
            serde_json::from_str(&call_tool(&plugin, &ext_bomb, 0, "inspect", "{}").unwrap())
                .unwrap();
        assert!(ext_res["container"]["parse_warning"].as_str().unwrap().contains("extended"));
    }

    #[test]
    fn test_bounded_unix_archive_parsing_and_viewport_row_scroll() {
        // Minimal Unix `ar` archive with 2 members
        let mut ar = b"!<arch>\n".to_vec();
        for (name, body) in [("foo.o/          ", b"hello" as &[u8]), ("bar.o/          ", b"world")]
        {
            ar.extend_from_slice(name.as_bytes());
            ar.extend_from_slice(b"0           0     0     100644  ");
            ar.extend_from_slice(format!("{:<10}", body.len()).as_bytes());
            ar.extend_from_slice(b"`\n");
            ar.extend_from_slice(body);
            if body.len() % 2 == 1 {
                ar.push(b'\n');
            }
        }
        let mut plugin = FileInspectorPlugin::default();
        let secs: Value =
            serde_json::from_str(&call_tool(&plugin, &ar, 0, "sections", "{}").unwrap()).unwrap();
        assert_eq!(secs["container_kind"], "archive");
        assert_eq!(secs["archive_members"], serde_json::json!(["foo.o", "bar.o"]));

        // Viewport row scrolling via cursor_offset when start_offset == 0
        let pe = synthetic_pe64_bytes();
        plugin
            .transform(TransformContext {
                bytes: &pe,
                cols: VIEW_COLS,
                start_offset: 0,
                cursor_offset: 0,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        let total_lines = plugin.line_count();
        assert!(total_lines >= 4);
        assert_eq!(plugin.get_pane_line(0, 0), Some("Format"));
        let second_cat = plugin.get_pane_line(0, 1).unwrap().to_string();

        // Advance cursor by 1 row (VIEW_COLS bytes) -> row 0 becomes previous row 1,
        // while agent_representation still carries the full unscrolled table!
        plugin
            .transform(TransformContext {
                bytes: &pe,
                cols: VIEW_COLS,
                start_offset: 0,
                cursor_offset: VIEW_COLS as u64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert_eq!(plugin.line_count(), total_lines - 1);
        assert_eq!(plugin.get_pane_line(0, 0), Some(second_cat.as_str()));
        assert!(plugin.get_agent_representation().contains("Format"));

        // Non-zero start_offset switches to carved-payload window scanner
        let carved_png = b"\x89PNG\r\n\x1A\n\x00\x00\x00\rIHDRhello_png_chunk";
        plugin
            .transform(TransformContext {
                bytes: carved_png,
                cols: VIEW_COLS,
                start_offset: 0x4000,
                cursor_offset: 0x4000,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert_eq!(plugin.get_pane_line(0, 0), Some("Window"));
        assert!(plugin.get_pane_line(2, 0).unwrap().contains("PNG image"));

        // Strict argument errors
        assert!(call_tool(&plugin, &pe, 0, "va_to_offset", "{}").is_err());
        assert!(
            call_tool(&plugin, &pe, 0, "va_to_offset", r#"{"va":1,"file_offset":2}"#)
                .is_err()
        );
        assert!(call_tool(&plugin, &pe, 0, "inspect", r#"{"bogus":1}"#).is_err());
        assert!(
            call_tool(&plugin, &pe, 0, "strings", r#"{"encoding":"ebcdic"}"#)
                .is_err()
        );
        assert!(call_tool(&plugin, &pe, 0, "nope", "{}").is_err());
    }
}
