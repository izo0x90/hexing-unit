//! Multi-architecture Capstone 0.14 disassembler, prologue scanner, and local basic-block CFG
//! C-ABI dynamic plugin for `hexing-unit` (`plugin.disassembler`).

pub mod arch;
pub mod cfg;
pub mod cfg_stream;
pub mod container;
pub(crate) mod container_macho;
pub mod container_source;
pub mod decode;
pub mod view;

use hexing_plugin_sdk::{
    HexingPlugin, PluginManifestSpec, ToolContext, TransformContext, export_plugin,
};
use serde_json::{Value, json};

use crate::arch::{ArchKind, SyntaxKind};
use crate::cfg::{
    DEFAULT_CFG_BLOCKS, DEFAULT_PROLOGUE_LIMIT, MAX_CFG_BLOCKS, MAX_PROLOGUE_LIMIT,
    build_basic_blocks,
};
use crate::cfg_stream::find_prologues_from_source;
use crate::container::DetectedContainer;
use crate::container_source::detect_container_from_source;
use crate::decode::{DEFAULT_DISASM_COUNT, MAX_DISASM_COUNT, disassemble_slice};
use crate::view::{DISASSEMBLER_PANES, DisasmViewportState, VIEW_COLS};

pub const PLUGIN_ID: &str = "plugin.disassembler";
pub const PLUGIN_NAME: &str = "Disassembler";
pub const PLUGIN_DESC: &str =
    "Multi-arch Capstone disassembler (x86/x86_64/ARM64/ARM/Thumb/RISC-V/MIPS), prologue scanner, and local basic-block CFG.";

pub const MCP_TOOL_SCHEMA: &str = r#"{
  "tools": [
    {
      "name": "detect_arch",
      "description": "Detect binary container format (ELF/PE/Mach-O/Fat), CPU architecture, entry point, and executable code regions.",
      "human_hint": "Run first on an unknown binary or firmware image to identify architecture and code offsets.",
      "agent_hint": "Call before disasm_at or basic_blocks to discover architecture, entry_file_offset, and VA mappings.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "properties": {},
        "additionalProperties": false
      }
    },
    {
      "name": "disasm_at",
      "description": "Disassemble up to 256 instructions starting at the cursor or explicit offset with control-flow classification and branch/RIP-relative resolution.",
      "human_hint": "Use --offset 0x... and optional --arg arch=arm64 --arg count=64 --arg base_va=0x401000 --arg syntax=att --arg skip_data=true.",
      "agent_hint": "Uses cursor_slice by default; pass offset/base_va/arch explicitly for raw slices or container code regions.",
      "slice_policy": "cursor_slice",
      "inputSchema": {
        "type": "object",
        "properties": {
          "arch": {
            "type": "string",
            "description": "Optional architecture ('auto' or x86_64/amd64, x86/i386, x86_16, arm64/aarch64, arm, thumb, riscv64/rv64, riscv32/rv32, mips32/mips, mips32be, mips64, mips64be)."
          },
          "count": {
            "type": "integer",
            "minimum": 1,
            "maximum": 256,
            "description": "Maximum number of instructions to decode (default 32, max 256)."
          },
          "base_va": {
            "type": ["integer", "string"],
            "minimum": 0,
            "description": "Optional virtual address of bytes[0] / slice_offset (integer or 0xHEX string) for accurate branch/PC-relative resolution."
          },
          "syntax": {
            "type": "string",
            "enum": ["intel", "att"],
            "description": "Optional x86 disassembly syntax ('intel' or 'att'; x86 architectures only)."
          },
          "skip_data": {
            "type": "boolean",
            "description": "Emit .byte rows for undecodable bytes and continue decoding (default true)."
          }
        },
        "additionalProperties": false
      }
    },
    {
      "name": "find_prologues",
      "description": "Scan executable code regions (or raw slice) for verified multi-architecture function prologues.",
      "human_hint": "Find candidate function entry points in stripped binaries or raw firmware images.",
      "agent_hint": "Uses file_head by default; returns tabular file_offset, va, region, pattern, and 2-instruction preview.",
      "slice_policy": "file_head",
      "inputSchema": {
        "type": "object",
        "properties": {
          "arch": {
            "type": "string",
            "description": "Optional architecture override (default 'auto')."
          },
          "base_va": {
            "type": ["integer", "string"],
            "minimum": 0,
            "description": "Optional base VA for raw slices (integer or 0xHEX string)."
          },
          "max_results": {
            "type": "integer",
            "minimum": 1,
            "maximum": 256,
            "description": "Maximum prologue hits to return (default 64, max 256)."
          }
        },
        "additionalProperties": false
      }
    },
    {
      "name": "basic_blocks",
      "description": "Recover a bounded, canonical local control-flow graph (disjoint basic blocks and edges) starting at cursor or offset.",
      "human_hint": "Recover function CFG blocks and jump/fallthrough edges at an entry point or branch target.",
      "agent_hint": "Uses cursor_slice by default; returns flat tabular blocks[] and edges[] compressed cleanly in Pure-TOON.",
      "slice_policy": "cursor_slice",
      "inputSchema": {
        "type": "object",
        "properties": {
          "arch": {
            "type": "string",
            "description": "Optional architecture override (default 'auto')."
          },
          "base_va": {
            "type": ["integer", "string"],
            "minimum": 0,
            "description": "Optional virtual address of bytes[0] / slice_offset (integer or 0xHEX string)."
          },
          "max_blocks": {
            "type": "integer",
            "minimum": 1,
            "maximum": 64,
            "description": "Maximum basic blocks to recover (default 32, max 64)."
          },
          "syntax": {
            "type": "string",
            "enum": ["intel", "att"],
            "description": "Optional x86 disassembly syntax ('intel' or 'att'; x86 architectures only)."
          }
        },
        "additionalProperties": false
      }
    }
  ]
}"#;

/// Main C-ABI plugin type (`Send + Sync`, zero bare `Capstone` fields).
#[derive(Debug, Default)]
pub struct DisassemblerPlugin {
    viewport: DisasmViewportState,
}

impl HexingPlugin for DisassemblerPlugin {
    fn manifest() -> PluginManifestSpec {
        PluginManifestSpec {
            id: PLUGIN_ID,
            name: PLUGIN_NAME,
            description: PLUGIN_DESC,
            panes: DISASSEMBLER_PANES,
            mcp_tool_json_schema: MCP_TOOL_SCHEMA,
        }
    }

    fn calculate_cols(&self, _total_width: usize) -> usize {
        VIEW_COLS
    }

    fn align_to_row_start(&self, offset: u64, _cols: usize) -> u64 {
        offset
    }

    fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        self.viewport.transform(ctx)
    }

    fn line_count(&self) -> usize {
        self.viewport.line_count()
    }

    fn get_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.viewport.get_pane_line(pane_idx, line_idx)
    }

    fn get_agent_representation(&self) -> &str {
        self.viewport.get_agent_representation()
    }

    fn invoke_tool(&self, ctx: ToolContext<'_>) -> Result<String, String> {
        let args = parse_args_object(ctx.args_json)?;
        let val = match ctx.tool_name {
            "detect_arch" => handle_detect_arch(&ctx, &args)?,
            "disasm_at" => handle_disasm_at(&ctx, &args)?,
            "find_prologues" => handle_find_prologues(&ctx, &args)?,
            "basic_blocks" => handle_basic_blocks(&ctx, &args)?,
            other => {
                return Err(format!(
                    "unknown tool '{}' on '{}': expected detect_arch, disasm_at, find_prologues, or basic_blocks",
                    other, PLUGIN_ID
                ));
            }
        };
        serde_json::to_string(&val).map_err(|e| format!("JSON serialization error: {}", e))
    }
}

export_plugin!(DisassemblerPlugin);

// ---------- Argument Parsing & Validation ----------

fn parse_args_object(raw: &str) -> Result<serde_json::Map<String, Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::Map::new());
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON arguments: {}", e))?;
    match val {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(serde_json::Map::new()),
        _ => Err("tool arguments must be a JSON object".to_string()),
    }
}

fn reject_unknown_keys(
    args: &serde_json::Map<String, Value>,
    allowed: &[&str],
    tool: &str,
) -> Result<(), String> {
    for k in args.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("tool '{}' received unexpected argument '{}'", tool, k));
        }
    }
    Ok(())
}

fn parse_optional_usize(
    args: &serde_json::Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    let n = val
        .as_u64()
        .ok_or_else(|| format!("argument '{}' must be a non-negative integer", key))?;
    let us = usize::try_from(n).map_err(|_| format!("argument '{}' out of range", key))?;
    if us < min || us > max {
        return Err(format!(
            "argument '{}' ({}) must be between {} and {}",
            key, us, min, max
        ));
    }
    Ok(us)
}

fn parse_optional_bool(
    args: &serde_json::Map<String, Value>,
    key: &str,
    default: bool,
) -> Result<bool, String> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    val.as_bool()
        .ok_or_else(|| format!("argument '{}' must be a boolean", key))
}

fn parse_optional_u64_addr(
    args: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if let Some(u) = val.as_u64() {
        return Ok(Some(u));
    }
    if let Some(s) = val.as_str() {
        let clean = s.trim().replace('_', "");
        let invalid = || {
            format!(
                "argument '{}' ('{}') is not a valid non-negative integer or 0xHEX address",
                key, s
            )
        };
        if clean.is_empty() || clean.starts_with('+') || clean.starts_with('-') {
            return Err(invalid());
        }
        let parsed = if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X"))
        {
            if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            u64::from_str_radix(hex, 16)
        } else {
            if !clean.chars().all(|c| c.is_ascii_digit()) {
                return Err(invalid());
            }
            clean.parse::<u64>()
        };
        return parsed.map(Some).map_err(|_| invalid());
    }
    Err(format!(
        "argument '{}' must be a non-negative integer or 0xHEX string",
        key
    ))
}

fn resolve_arch_arg(
    args: &serde_json::Map<String, Value>,
    detected: &DetectedContainer,
) -> Result<(ArchKind, &'static str), String> {
    let Some(val) = args.get("arch") else {
        return Ok((detected.arch, detected.arch_source));
    };
    let raw = val
        .as_str()
        .ok_or_else(|| "argument 'arch' must be a string".to_string())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok((detected.arch, detected.arch_source));
    }
    let arch = ArchKind::parse(trimmed).ok_or_else(|| {
        format!(
            "unsupported arch '{}': expected auto, x86_64, x86, x86_16, arm64, arm, thumb, riscv64, riscv32, mips32, mips32be, mips64, or mips64be",
            trimmed
        )
    })?;
    Ok((arch, "explicit"))
}

fn resolve_syntax_arg(
    args: &serde_json::Map<String, Value>,
    arch: ArchKind,
) -> Result<SyntaxKind, String> {
    let explicit = match args.get("syntax") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| "argument 'syntax' must be a string ('intel' or 'att')".to_string())?,
        ),
    };
    SyntaxKind::resolve(arch, explicit)
}

fn resolve_base_va(
    explicit: Option<u64>,
    detected: &DetectedContainer,
    slice_offset: u64,
) -> (u64, &'static str) {
    if let Some(va) = explicit {
        return (va, "explicit");
    }
    if let Some(mapped) = detected.map_file_offset_to_va(slice_offset) {
        return (mapped, "container_section");
    }
    (slice_offset, "file_offset")
}

fn merge_warnings(a: Option<String>, b: Option<String>) -> String {
    match (a, b) {
        (Some(x), Some(y)) if !x.is_empty() && !y.is_empty() => format!("{}; {}", x, y),
        (Some(x), _) => x,
        (_, Some(y)) => y,
        (None, None) => String::new(),
    }
}

fn effective_file_size(ctx: &ToolContext<'_>) -> u64 {
    if ctx.source.is_available() {
        ctx.source.total_len()
    } else {
        ctx.bytes.len() as u64
    }
}

// ---------- Tool Handlers ----------

fn handle_detect_arch(
    ctx: &ToolContext<'_>,
    args: &serde_json::Map<String, Value>,
) -> Result<Value, String> {
    reject_unknown_keys(args, &[], "detect_arch")?;
    let det = detect_container_from_source(ctx.source, ctx.bytes, ctx.offset);
    let regions: Vec<Value> = det
        .code_regions
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "file_offset": format!("0x{:x}", r.file_offset),
                "va": format!("0x{:x}", r.va),
                "size": r.size,
            })
        })
        .collect();
    Ok(json!({
        "format": det.format,
        "arch": det.arch.as_str(),
        "arch_source": det.arch_source,
        "bits": det.bits,
        "endian": det.endian,
        "entry_va": det.entry_va.map(|v| format!("0x{:x}", v)).unwrap_or_default(),
        "entry_file_offset": det.entry_file_offset.map(|v| format!("0x{:x}", v)).unwrap_or_default(),
        "thumb_entry": det.thumb_entry,
        "file_size": effective_file_size(ctx),
        "slice_offset": format!("0x{:x}", ctx.offset),
        "slice_len": ctx.bytes.len(),
        "warning": det.warning.unwrap_or_default(),
        "code_regions": regions,
    }))
}

fn handle_disasm_at(
    ctx: &ToolContext<'_>,
    args: &serde_json::Map<String, Value>,
) -> Result<Value, String> {
    reject_unknown_keys(
        args,
        &["arch", "count", "base_va", "syntax", "skip_data"],
        "disasm_at",
    )?;
    let det = detect_container_from_source(ctx.source, ctx.bytes, ctx.offset);
    let (arch, arch_source) = resolve_arch_arg(args, &det)?;
    let count = parse_optional_usize(args, "count", DEFAULT_DISASM_COUNT, 1, MAX_DISASM_COUNT)?;
    let explicit_va = parse_optional_u64_addr(args, "base_va")?;
    let syntax = resolve_syntax_arg(args, arch)?;
    let skip_data = parse_optional_bool(args, "skip_data", true)?;
    let (base_va, va_source) = resolve_base_va(explicit_va, &det, ctx.offset);

    let dis = disassemble_slice(ctx.bytes, ctx.offset, base_va, arch, syntax, count, skip_data)?;
    let next_offset = ctx.offset.saturating_add(dis.bytes_consumed as u64);
    let effective_base = if arch.is_thumb() { base_va & !1 } else { base_va };
    let next_va = effective_base.saturating_add(dis.bytes_consumed as u64);
    let warn = merge_warnings(
        if arch_source == "explicit" { None } else { det.warning },
        dis.warning,
    );
    let insns: Vec<_> = dis.instructions.iter().map(|i| i.to_dto()).collect();

    Ok(json!({
        "arch": arch.as_str(),
        "arch_source": arch_source,
        "syntax": syntax.as_str(),
        "slice_offset": format!("0x{:x}", ctx.offset),
        "base_va": format!("0x{:x}", effective_base),
        "va_source": va_source,
        "next_offset": format!("0x{:x}", next_offset),
        "next_va": format!("0x{:x}", next_va),
        "bytes_consumed": dis.bytes_consumed,
        "insn_count": insns.len(),
        "truncated": dis.truncated,
        "warning": warn,
        "instructions": insns,
    }))
}

fn handle_find_prologues(
    ctx: &ToolContext<'_>,
    args: &serde_json::Map<String, Value>,
) -> Result<Value, String> {
    reject_unknown_keys(args, &["arch", "base_va", "max_results"], "find_prologues")?;
    let det = detect_container_from_source(ctx.source, ctx.bytes, ctx.offset);
    let (arch, arch_source) = resolve_arch_arg(args, &det)?;
    let explicit_va = parse_optional_u64_addr(args, "base_va")?;
    let max_results = parse_optional_usize(
        args,
        "max_results",
        DEFAULT_PROLOGUE_LIMIT,
        1,
        MAX_PROLOGUE_LIMIT,
    )?;
    let scan = find_prologues_from_source(
        ctx.source,
        ctx.bytes,
        ctx.offset,
        arch,
        &det,
        explicit_va,
        max_results,
    )?;
    let warn = merge_warnings(
        if arch_source == "explicit" { None } else { det.warning },
        scan.warning,
    );
    Ok(json!({
        "arch": arch.as_str(),
        "arch_source": arch_source,
        "slice_offset": format!("0x{:x}", ctx.offset),
        "scanned_bytes": scan.scanned_bytes,
        "hit_count": scan.hits.len(),
        "truncated": scan.truncated,
        "warning": warn,
        "prologues": scan.hits,
    }))
}

fn handle_basic_blocks(
    ctx: &ToolContext<'_>,
    args: &serde_json::Map<String, Value>,
) -> Result<Value, String> {
    reject_unknown_keys(args, &["arch", "base_va", "max_blocks", "syntax"], "basic_blocks")?;
    let det = detect_container_from_source(ctx.source, ctx.bytes, ctx.offset);
    let (arch, arch_source) = resolve_arch_arg(args, &det)?;
    let explicit_va = parse_optional_u64_addr(args, "base_va")?;
    let max_blocks = parse_optional_usize(
        args,
        "max_blocks",
        DEFAULT_CFG_BLOCKS,
        1,
        MAX_CFG_BLOCKS,
    )?;
    let syntax = resolve_syntax_arg(args, arch)?;
    let (base_va, va_source) = resolve_base_va(explicit_va, &det, ctx.offset);

    let cfg_out = build_basic_blocks(ctx.bytes, ctx.offset, base_va, arch, syntax, max_blocks)?;
    let effective_base = if arch.is_thumb() { base_va & !1 } else { base_va };
    let warn = merge_warnings(
        if arch_source == "explicit" { None } else { det.warning },
        cfg_out.warning,
    );
    Ok(json!({
        "arch": arch.as_str(),
        "arch_source": arch_source,
        "syntax": syntax.as_str(),
        "slice_offset": format!("0x{:x}", ctx.offset),
        "base_va": format!("0x{:x}", effective_base),
        "va_source": va_source,
        "block_count": cfg_out.blocks.len(),
        "edge_count": cfg_out.edges.len(),
        "truncated": cfg_out.truncated,
        "warning": warn,
        "blocks": cfg_out.blocks,
        "edges": cfg_out.edges,
    }))
}

#[cfg(test)]
mod tests;
