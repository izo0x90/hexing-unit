//! JSON Schema builders and strict argument parsers for core MCP tools.

use std::collections::HashSet;

use crate::app_config::McpConfig;
use crate::buffered_file::size::parse_offset_or_size;
use crate::config::{
    DEFAULT_DIFF_CHUNK_BYTES, DEFAULT_DIFF_PREVIEW_BYTES, DEFAULT_MCP_DIFF_MAX_RUNS,
    DEFAULT_MCP_DIFF_MAX_SCAN_BYTES, DEFAULT_MCP_DIFF_TIMEOUT_MS, DEFAULT_MCP_SEARCH_MAX_MATCHES,
    DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES, DEFAULT_MCP_SEARCH_TIMEOUT_MS, DEFAULT_SEARCH_OVERLAP_BYTES,
    DEFAULT_STREAM_CHUNK_BYTES, MAX_CROSS_SLOT_TARGETS, MAX_DIFF_PREVIEW_BYTES, MAX_MCP_COLS,
    MAX_MCP_DIFF_RUNS, MAX_MCP_ROWS, MAX_MCP_SEARCH_MATCHES, MAX_MCP_VIEWPORT_BYTES,
};
use crate::cross_slot::SearchScope;
use crate::diff_stream::DiffBudget;
use crate::mcp::McpError;
use crate::search::{ParsedSearchQuery, QueryMode, SearchQueryOptions};
use crate::search_context::{
    DEFAULT_READ_CONTEXT_AFTER, DEFAULT_READ_CONTEXT_BEFORE, MAX_SEARCH_CONTEXT_BYTES,
    MAX_SEARCH_CONTEXT_MATCH_BYTES, MAX_SEARCH_HISTORY_PER_SLOT,
};
use crate::search_stream::{SearchBudget, SearchDirection};
use crate::slots::{PinId, SlotId};

const TOON_SECTION_OVERHEAD: usize = 32;

pub(crate) fn core_tool_allowed_keys(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "read_viewport" => Some(&["slot_id", "cols", "rows"]),
        "read_bytes" => Some(&["slot_id", "offset", "length"]),
        "read_context" => Some(&["slot_id", "offset", "before_bytes", "after_bytes"]),
        "list_available_views" => Some(&[]),
        "set_view_mode" => Some(&["view_id", "slot_id"]),
        "navigate_offset" => Some(&["offset", "slot_id", "cols", "rows", "include_viewport"]),
        "open_file" => Some(&["path", "offset", "backing", "preload", "focus", "view_id"]),
        "slot_info" | "file_info" => Some(&["slot_id"]),
        "list_workspace_files" => Some(&[
            "path",
            "query",
            "include_hidden",
            "respect_gitignore",
            "sniff_binary",
            "max_entries",
            "max_depth",
        ]),
        "search" => Some(&[
            "query",
            "mode",
            "literal",
            "case_insensitive",
            "from_cursor",
            "scope",
            "slot_id",
            "slot_ids",
            "resume_slot_id",
            "start_offset",
            "end_offset",
            "direction",
            "max_matches",
            "max_scan_bytes",
            "timeout_ms",
            "context_bytes",
        ]),
        "search_history" => Some(&["slot_id", "limit", "clear"]),
        "list_slots" => Some(&[]),
        "close_slot" => Some(&["slot_id"]),
        "pin_region" => Some(&["slot_id", "offset", "len", "label"]),
        "unpin_region" => Some(&["slot_id", "pin_id"]),
        "derive_slot" => Some(crate::mcp_transform::DERIVE_SLOT_ALLOWED_KEYS),
        "compare_slots" => Some(&[
            "slot_a",
            "slot_b",
            "offset_a",
            "offset_b",
            "len_a",
            "len_b",
            "max_diffs",
            "max_scan_bytes",
            "timeout_ms",
            "preview_bytes",
        ]),
        _ => None,
    }
}

pub(crate) fn is_core_tool_name(name: &str) -> bool {
    core_tool_allowed_keys(name).is_some()
}

pub(crate) fn validate_core_tool_args(
    tool_name: &str,
    args: &serde_json::Value,
) -> Result<(), McpError> {
    let Some(obj) = args.as_object() else {
        return Err(McpError::InvalidArgs(
            "Parameter 'arguments' must be a JSON object".to_string(),
        ));
    };
    if let Some(allowed) = core_tool_allowed_keys(tool_name) {
        for key in obj.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(McpError::InvalidArgs(format!(
                    "Unknown parameter '{}' for tool '{}'",
                    key, tool_name
                )));
            }
        }
    }
    Ok(())
}

fn slot_id_schema_prop() -> serde_json::Value {
    serde_json::json!({
        "type": ["string", "integer"],
        "description": "Optional target slot_id (e.g. 's1' or 1). Defaults to the active Focus Slot."
    })
}

pub(crate) fn parse_slot_id_value(
    val: &serde_json::Value,
    key: &str,
) -> Result<SlotId, McpError> {
    if let Some(s) = val.as_str() {
        return SlotId::parse(s)
            .ok_or_else(|| McpError::InvalidArgs(format!("Invalid {} '{}'", key, s)));
    }
    if let Some(n) = val.as_u64() {
        if n > 0 {
            return Ok(SlotId(n));
        }
    }
    Err(McpError::InvalidArgs(format!(
        "{} must be a positive integer or string like 's1'",
        key
    )))
}

pub(crate) fn parse_optional_slot_id_key(
    args: &serde_json::Value,
    key: &str,
) -> Result<Option<SlotId>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    parse_slot_id_value(val, key).map(Some)
}

/// Parses an optional `slot_id` parameter (`"s1"`, `"1"`, or positive integer) from MCP args.
pub fn parse_optional_slot_id(args: &serde_json::Value) -> Result<Option<SlotId>, McpError> {
    parse_optional_slot_id_key(args, "slot_id")
}

pub(crate) fn parse_optional_slot_id_list(
    args: &serde_json::Value,
    key: &str,
) -> Result<Option<Vec<SlotId>>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val
        .as_array()
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be an array", key)))?;
    if arr.is_empty() || arr.len() > MAX_CROSS_SLOT_TARGETS {
        return Err(McpError::InvalidArgs(format!(
            "Parameter '{}' must contain between 1 and {} slot_ids",
            key, MAX_CROSS_SLOT_TARGETS
        )));
    }
    let mut ids = Vec::with_capacity(arr.len());
    let mut seen = HashSet::with_capacity(arr.len());
    for item in arr {
        let sid = parse_slot_id_value(item, key)?;
        if !seen.insert(sid) {
            return Err(McpError::InvalidArgs(format!(
                "Duplicate slot_id '{}' in '{}'",
                sid, key
            )));
        }
        ids.push(sid);
    }
    Ok(Some(ids))
}

pub(crate) fn parse_optional_pin_id(args: &serde_json::Value) -> Result<Option<PinId>, McpError> {
    let Some(val) = args.get("pin_id") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    if let Some(s) = val.as_str() {
        return PinId::parse(s)
            .map(Some)
            .ok_or_else(|| McpError::InvalidArgs(format!("Invalid pin_id '{}'", s)));
    }
    if let Some(n) = val.as_u64() {
        if n > 0 {
            return Ok(Some(PinId(n)));
        }
    }
    Err(McpError::InvalidArgs(
        "pin_id must be a positive integer or string like 'p1'".to_string(),
    ))
}

pub(crate) fn parse_optional_u64(
    args: &serde_json::Value,
    key: &str,
) -> Result<Option<u64>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_u64().map(Some).ok_or_else(|| {
        McpError::InvalidArgs(format!("Parameter '{}' must be a non-negative integer", key))
    })
}

/// Parses an optional byte offset or size accepting either a non-negative JSON integer
/// or a string supported by `parse_offset_or_size` (decimal, `0xHEX`, `KiB`/`MiB`/`KB`/`MB`).
pub(crate) fn parse_optional_offset_or_size(
    args: &serde_json::Value,
    key: &str,
) -> Result<Option<u64>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    if let Some(n) = val.as_u64() {
        return Ok(Some(n));
    }
    if let Some(s) = val.as_str() {
        let parsed = parse_offset_or_size(s)
            .map_err(|e| McpError::InvalidArgs(format!("Invalid '{}' '{}': {}", key, s, e)))?;
        return Ok(Some(parsed));
    }
    Err(McpError::InvalidArgs(format!(
        "Parameter '{}' must be a non-negative integer or offset/size string",
        key
    )))
}

pub(crate) fn parse_optional_bool(
    args: &serde_json::Value,
    key: &str,
) -> Result<Option<bool>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_bool()
        .map(Some)
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be a boolean", key)))
}

pub(crate) fn parse_optional_str<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> Result<Option<&'a str>, McpError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_str()
        .map(Some)
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be a string", key)))
}

/// Strictly validates optional `cols` and `rows` viewport overrides against MCP bounds
/// (`1..=MAX_MCP_COLS`, `1..=MAX_MCP_ROWS`, `cols * rows <= MAX_MCP_VIEWPORT_BYTES`).
pub(crate) fn parse_optional_viewport_dims(
    args: &serde_json::Value,
    mcp_config: &McpConfig,
) -> Result<(Option<usize>, Option<usize>), McpError> {
    let cols = match parse_optional_u64(args, "cols")? {
        Some(v) if v >= 1 && v <= MAX_MCP_COLS as u64 => Some(v as usize),
        Some(_) => {
            return Err(McpError::InvalidArgs(format!(
                "Parameter 'cols' must be between 1 and {}",
                MAX_MCP_COLS
            )));
        }
        None => None,
    };
    let rows = match parse_optional_u64(args, "rows")? {
        Some(v) if v >= 1 && v <= MAX_MCP_ROWS as u64 => Some(v as usize),
        Some(_) => {
            return Err(McpError::InvalidArgs(format!(
                "Parameter 'rows' must be between 1 and {}",
                MAX_MCP_ROWS
            )));
        }
        None => None,
    };
    let eff_cols = cols.unwrap_or(mcp_config.default_viewport_cols);
    let eff_rows = rows.unwrap_or(mcp_config.default_viewport_rows);
    let total = eff_cols.saturating_mul(eff_rows);
    if total > MAX_MCP_VIEWPORT_BYTES {
        return Err(McpError::InvalidArgs(format!(
            "Viewport cols * rows ({}) exceeds maximum of {} bytes",
            total, MAX_MCP_VIEWPORT_BYTES
        )));
    }
    Ok((cols, rows))
}

fn read_bytes_schema(slot_prop: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": "read_bytes",
        "description": "Reads a bounded raw byte slice from a slot as lowercase hex and printable ASCII preview (fast, token-efficient alternative to read_viewport).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "slot_id": slot_prop.clone(),
                "offset": { "type": ["integer", "string"], "description": "Starting byte offset (integer, 0xHEX, or unit string like '4KiB'; defaults to 0)" },
                "length": { "type": ["integer", "string"], "description": "Byte length to read (defaults to mcp.default_read_bytes; capped at mcp.max_read_bytes)" }
            },
            "additionalProperties": false
        }
    })
}

fn read_context_schema(slot_prop: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": "read_context",
        "description": "Reads bounded before/after raw byte context around an anchor offset (or current cursor) as split lowercase hex and printable ASCII previews.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "slot_id": slot_prop.clone(),
                "offset": { "type": ["integer", "string"], "description": "Anchor byte offset (integer, 0xHEX, or unit string; defaults to target slot cursor_offset)" },
                "before_bytes": { "type": ["integer", "string"], "default": DEFAULT_READ_CONTEXT_BEFORE, "description": "Bytes to read immediately before offset (default 64; before_bytes + after_bytes <= mcp.max_read_bytes)" },
                "after_bytes": { "type": ["integer", "string"], "default": DEFAULT_READ_CONTEXT_AFTER, "description": "Bytes to read starting at offset (default 64; before_bytes + after_bytes <= mcp.max_read_bytes)" }
            },
            "additionalProperties": false
        }
    })
}

fn search_history_schema(slot_prop: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": "search_history",
        "description": "Inspects or clears the per-slot stateful search history ring buffer (newest first, up to 32 entries per slot).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "slot_id": slot_prop.clone(),
                "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_HISTORY_PER_SLOT, "default": MAX_SEARCH_HISTORY_PER_SLOT, "description": "Maximum recent entries to return (1..=32, default 32)" },
                "clear": { "type": "boolean", "default": false, "description": "If true, clears the slot's search history and returns cleared_count" }
            },
            "additionalProperties": false
        }
    })
}

pub(crate) fn core_navigation_tool_schemas() -> Vec<serde_json::Value> {
    let slot_prop = slot_id_schema_prop();
    vec![
        serde_json::json!({
            "name": "read_viewport",
            "description": "Reads the formatted viewport table of the active Focus Slot (or specified Ambient slot_id) around its current cursor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot_id": slot_prop.clone(),
                    "cols": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_COLS, "description": "Optional column/width override for this read" },
                    "rows": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_ROWS, "description": "Optional row/height override for this read" }
                },
                "additionalProperties": false
            }
        }),
        read_bytes_schema(&slot_prop),
        read_context_schema(&slot_prop),
        serde_json::json!({
            "name": "list_available_views",
            "description": "Lists all registered built-in and dynamic C-ABI plugin views, returning their unique view_id strings, names, and descriptions.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        serde_json::json!({
            "name": "set_view_mode",
            "description": "Switches the view mode of the Focus Slot (or specified Ambient slot_id) using a view_id from list_available_views.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "view_id": { "type": "string", "description": "Target view mode identifier (e.g. 'core.hex_symbol', 'core.plain_text', or a plugin view_id)" },
                    "slot_id": slot_prop.clone()
                },
                "required": ["view_id"],
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "navigate_offset",
            "description": "Moves the cursor of the Focus Slot (or specified Ambient slot_id) to a target byte offset, optionally returning the viewport.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": ["integer", "string"], "description": "Absolute byte offset (integer, 0xHEX, or unit string like '4KiB')" },
                    "slot_id": slot_prop,
                    "cols": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_COLS, "description": "Optional column/width override" },
                    "rows": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_ROWS, "description": "Optional row/height override" },
                    "include_viewport": { "type": "boolean", "description": "If true, appends the rendered TOON viewport table" }
                },
                "required": ["offset"],
                "additionalProperties": false
            }
        }),
    ]
}

fn open_file_and_info_schemas(slot_prop: &serde_json::Value) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "open_file",
            "description": "Opens a file within the workspace into a Focus or Ambient slot, reusing existing canonical paths and optionally switching view_id atomically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute or workspace-relative file path to open" },
                    "offset": { "type": ["integer", "string"], "description": "Optional byte offset (integer, 0xHEX, or unit string; preserves saved cursor when omitted on reuse)" },
                    "backing": { "type": "string", "enum": ["auto", "snapshot", "heap", "mmap", "pread"], "description": "Optional backing mode override" },
                    "preload": { "type": "boolean", "description": "Optional non-blocking mmap warmup hint" },
                    "focus": { "type": "boolean", "default": true, "description": "If true (default), focus this slot; if false, open as an Ambient slot" },
                    "view_id": { "type": "string", "description": "Optional view_id to apply atomically on open (e.g. 'core.hex_symbol', 'core.plain_text', or a plugin view_id)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "slot_info",
            "description": "Returns metadata for the Focus Slot (or specified slot_id): path, size, backing, staleness, RAM usage, pins, view_id, cursor, status, and recent search history.",
            "inputSchema": {
                "type": "object",
                "properties": { "slot_id": slot_prop.clone() },
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "file_info",
            "description": "Alias for slot_info: returns metadata for the Focus Slot (or specified slot_id).",
            "inputSchema": {
                "type": "object",
                "properties": { "slot_id": slot_prop.clone() },
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "list_workspace_files",
            "description": "Lists files inside the confined workspace root honoring .gitignore, hidden-file filters, depth/entry bounds, and optional fuzzy query matching.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional workspace-relative or confined subdirectory to list" },
                    "query": { "type": "string", "description": "Optional fuzzy filter substring applied to relative paths" },
                    "include_hidden": { "type": "boolean", "default": false, "description": "Include dotfiles and hidden directories" },
                    "respect_gitignore": { "type": "boolean", "default": true, "description": "Honor .gitignore rules when walking" },
                    "sniff_binary": { "type": "boolean", "default": false, "description": "If true, sniffs up to 512 bytes of each file to detect binary content; if false (default), classifies is_binary via O(1) extension heuristics" },
                    "max_entries": { "type": "integer", "minimum": 1, "description": "Maximum files to return (clamped to mcp.max_list_files)" },
                    "max_depth": { "type": "integer", "minimum": 1, "description": "Maximum directory traversal depth (clamped to mcp.workspace_max_depth)" }
                },
                "additionalProperties": false
            }
        }),
    ]
}

fn search_tool_schema(slot_prop: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "name": "search",
        "description": "Runs a resumable directional streaming SIMD text or hex search over a single slot, an explicit list of slot_ids, or all open slots. Defaults to scanning from offset 0 (forward) or EOF (backward) unless start_offset or from_cursor=true is specified.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search pattern (regex/literal text for mode='text', or exact/masked hex bytes like '48 8B ?? 4? C3' for mode='hex')" },
                "mode": { "type": "string", "enum": ["text", "hex"], "description": "Search interpretation mode: 'text' or 'hex'" },
                "literal": { "type": "boolean", "default": false, "description": "Treat text query as an exact literal string (disables regex syntax; invalid with mode='hex')" },
                "case_insensitive": { "type": "boolean", "default": false, "description": "Case-insensitive ASCII/UTF-8 matching for text queries (invalid with mode='hex')" },
                "from_cursor": { "type": "boolean", "default": false, "description": "For single-slot search (mutually exclusive with start_offset): start from the slot's current cursor instead of 0/EOF (compatible with end_offset)" },
                "scope": { "type": "string", "enum": ["slot", "slots", "all_slots"], "default": "slot", "description": "Target scope: 'slot' (single slot, default), 'slots' (explicit slot_ids), or 'all_slots' (all open slots in ascending slot_id order)" },
                "slot_id": slot_prop.clone(),
                "slot_ids": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_CROSS_SLOT_TARGETS,
                    "items": { "type": ["string", "integer"] },
                    "description": "Explicit ordered list of unique slot_ids to scan (mutually exclusive with slot_id)"
                },
                "resume_slot_id": { "type": ["string", "integer"], "description": "Multi-slot pagination cursor: slot_id to resume from (requires start_offset and multi-slot scope)" },
                "start_offset": { "type": ["integer", "string"], "description": "Byte offset to begin scanning from (integer, 0xHEX, or unit string; defaults to 0 forward / EOF backward unless from_cursor=true)" },
                "end_offset": { "type": ["integer", "string"], "description": "Optional bound offset for single-slot range search (integer, 0xHEX, or unit string; exclusive upper bound forward, inclusive lower bound backward)" },
                "direction": { "type": "string", "enum": ["forward", "backward"], "default": "forward", "description": "Scan direction from start_offset: 'forward' (default) or 'backward'" },
                "max_matches": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_SEARCH_MATCHES, "default": DEFAULT_MCP_SEARCH_MAX_MATCHES, "description": "Maximum matches to return per slice (capped at 50)" },
                "max_scan_bytes": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES, "description": "Byte budget per slice (default 256 MiB; 0 = unlimited). Resume from next_offset (and next_slot_id for multi-slot) when done=false." },
                "timeout_ms": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_TIMEOUT_MS, "description": "Wall-clock time budget in milliseconds per slice (default 5000ms; 0 = unlimited)." },
                "context_bytes": { "type": "integer", "minimum": 0, "maximum": MAX_SEARCH_CONTEXT_BYTES, "default": 0, "description": format!("Optional raw byte context captured before and after each match (0..={}; adds ctx_start/ctx_hex/ctx_ascii columns; inline match span capped at {}B)", MAX_SEARCH_CONTEXT_BYTES, MAX_SEARCH_CONTEXT_MATCH_BYTES) }
            },
            "required": ["query", "mode"],
            "additionalProperties": false
        }
    })
}

pub(crate) fn core_session_tool_schemas() -> Vec<serde_json::Value> {
    let slot_prop = slot_id_schema_prop();
    let mut schemas = open_file_and_info_schemas(&slot_prop);
    schemas.push(search_tool_schema(&slot_prop));
    schemas.push(search_history_schema(&slot_prop));
    schemas
}

fn compare_slots_schema() -> serde_json::Value {
    serde_json::json!({
        "name": "compare_slots",
        "description": "Runs a resumable streaming binary comparison across two open slots (or two regions of the same slot when slot_a == slot_b), returning coalesced differing byte runs with compact hex previews and exact continuation cursors.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "slot_a": { "type": ["string", "integer"], "description": "First target slot_id (e.g. 's1' or 1)" },
                "slot_b": { "type": ["string", "integer"], "description": "Second target slot_id (e.g. 's2' or 2; may equal slot_a)" },
                "offset_a": { "type": ["integer", "string"], "default": 0, "description": "Starting byte offset in slot_a (integer, 0xHEX, or unit string; default 0)" },
                "offset_b": { "type": ["integer", "string"], "default": 0, "description": "Starting byte offset in slot_b (integer, 0xHEX, or unit string; default 0)" },
                "len_a": { "type": ["integer", "string"], "description": "Optional byte length limit for slot_a (integer, 0xHEX, or unit string; defaults to remaining bytes to EOF)" },
                "len_b": { "type": ["integer", "string"], "description": "Optional byte length limit for slot_b (integer, 0xHEX, or unit string; defaults to remaining bytes to EOF)" },
                "max_diffs": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_DIFF_RUNS, "default": DEFAULT_MCP_DIFF_MAX_RUNS, "description": "Maximum contiguous diff runs to return per slice (capped at 200)" },
                "max_scan_bytes": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_DIFF_MAX_SCAN_BYTES, "description": "Byte comparison budget per slice (default 64 MiB; 0 = unlimited)" },
                "timeout_ms": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_DIFF_TIMEOUT_MS, "description": "Wall-clock timeout in milliseconds per slice (default 5000ms; 0 = unlimited)" },
                "preview_bytes": { "type": "integer", "minimum": 0, "maximum": MAX_DIFF_PREVIEW_BYTES, "default": DEFAULT_DIFF_PREVIEW_BYTES, "description": "Hex preview bytes captured per side of each diff run (0..=64, default 32)" }
            },
            "required": ["slot_a", "slot_b"],
            "additionalProperties": false
        }
    })
}

pub(crate) fn core_slot_tool_schemas() -> Vec<serde_json::Value> {
    let slot_prop = slot_id_schema_prop();
    vec![
        serde_json::json!({
            "name": "list_slots",
            "description": "Lists all open Focus and Ambient file slots, their active backings, cursors, pins, staleness, and global RAM budget usage.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        serde_json::json!({
            "name": "close_slot",
            "description": "Closes a slot (defaulting to the Focus Slot) and releases its backing and pinned slices, promoting the MRU remaining slot if needed.",
            "inputSchema": {
                "type": "object",
                "properties": { "slot_id": slot_prop.clone() },
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "pin_region",
            "description": "Copies a byte slice [offset, offset+len) into private RAM on the target slot for zero-syscall, SIGBUS-immune inspection under the global RAM cap.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot_id": slot_prop.clone(),
                    "offset": { "type": ["integer", "string"], "description": "Start byte offset to pin (integer, 0xHEX, or unit string)" },
                    "len": { "type": ["integer", "string"], "description": "Number of bytes to pin into private RAM (integer, 0xHEX, or unit string; must be >= 1)" },
                    "label": { "type": "string", "description": "Optional human/agent label for this pinned slice" }
                },
                "required": ["offset", "len"],
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "unpin_region",
            "description": "Releases a specific pin_id (or all pinned slices when pin_id is omitted) on the target slot, immediately freeing private RAM.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slot_id": slot_prop,
                    "pin_id": { "type": ["string", "integer"], "description": "Optional pin_id (e.g. 'p1' or 1); omit to unpin all regions on the slot" }
                },
                "additionalProperties": false
            }
        }),
        compare_slots_schema(),
    ]
}

pub(crate) fn core_host_tool_schemas() -> Vec<serde_json::Value> {
    let mut schemas = core_navigation_tool_schemas();
    schemas.extend(core_session_tool_schemas());
    schemas.extend(core_slot_tool_schemas());
    schemas.push(crate::mcp_transform::derive_slot_tool_schema());
    schemas
}

pub(crate) fn parse_search_mode(
    query: &str,
    mode: &str,
    literal: bool,
    case_insensitive: Option<bool>,
) -> Result<SearchQueryOptions, McpError> {
    if query.is_empty() {
        return Err(McpError::InvalidArgs(
            "Search query must not be empty".to_string(),
        ));
    }
    let query_mode = match mode {
        "hex" => QueryMode::Hex,
        "text" => QueryMode::Text,
        _ => {
            return Err(McpError::InvalidArgs(format!(
                "Invalid search mode '{}': expected 'text' or 'hex'",
                mode
            )));
        }
    };
    let options = SearchQueryOptions {
        mode: query_mode,
        literal,
        case_insensitive,
    };
    ParsedSearchQuery::parse_with_options(query, options)
        .map_err(|e| McpError::InvalidArgs(format!("Invalid search pattern: {}", e)))?;
    Ok(options)
}

pub(crate) struct ParsedSearchToolArgs {
    pub query: String,
    pub mode: String,
    pub query_options: SearchQueryOptions,
    pub from_cursor: bool,
    pub direction: SearchDirection,
    pub scope: SearchScope,
    pub slot_id: Option<SlotId>,
    pub resume_slot_id: Option<SlotId>,
    pub start_offset: Option<u64>,
    pub end_offset: Option<u64>,
    pub budget: SearchBudget,
    pub context_bytes: usize,
}

fn resolve_search_scope(
    scope_raw: Option<&str>,
    slot_id: Option<SlotId>,
    slot_ids: Option<Vec<SlotId>>,
) -> Result<SearchScope, McpError> {
    if slot_id.is_some() && slot_ids.is_some() {
        return Err(McpError::InvalidArgs(
            "Parameters 'slot_id' and 'slot_ids' are mutually exclusive".to_string(),
        ));
    }
    match scope_raw {
        None => Ok(match slot_ids {
            Some(ids) => SearchScope::ExplicitSlots(ids),
            None => SearchScope::FocusSlot,
        }),
        Some("slot") => {
            if slot_ids.is_some() {
                return Err(McpError::InvalidArgs(
                    "Parameter 'slot_ids' is not valid when scope='slot'".to_string(),
                ));
            }
            Ok(SearchScope::FocusSlot)
        }
        Some("slots") => {
            if slot_id.is_some() {
                return Err(McpError::InvalidArgs(
                    "Parameter 'slot_id' is not valid when scope='slots'".to_string(),
                ));
            }
            let ids = slot_ids.ok_or_else(|| {
                McpError::InvalidArgs("Parameter 'slot_ids' is required when scope='slots'".into())
            })?;
            Ok(SearchScope::ExplicitSlots(ids))
        }
        Some("all_slots") => {
            if slot_id.is_some() || slot_ids.is_some() {
                return Err(McpError::InvalidArgs(
                    "Parameters 'slot_id'/'slot_ids' are not valid when scope='all_slots'".into(),
                ));
            }
            Ok(SearchScope::AllSlots)
        }
        Some(other) => Err(McpError::InvalidArgs(format!(
            "Invalid scope '{}': expected 'slot', 'slots', or 'all_slots'",
            other
        ))),
    }
}

fn validate_search_bounds(
    scope: &SearchScope,
    direction: SearchDirection,
    from_cursor: bool,
    resume_slot_id: Option<SlotId>,
    start_offset: Option<u64>,
    end_offset: Option<u64>,
) -> Result<(), McpError> {
    let is_multi = !matches!(scope, SearchScope::FocusSlot);
    if from_cursor && start_offset.is_some() {
        return Err(McpError::InvalidArgs(
            "Parameters 'from_cursor' and 'start_offset' are mutually exclusive".to_string(),
        ));
    }
    if is_multi {
        if from_cursor {
            return Err(McpError::InvalidArgs(
                "Parameter 'from_cursor' is only supported for single-slot search".to_string(),
            ));
        }
        if end_offset.is_some() {
            return Err(McpError::InvalidArgs(
                "Parameter 'end_offset' is only supported for single-slot search".to_string(),
            ));
        }
        if let Some(rid) = resume_slot_id {
            if start_offset.is_none() {
                return Err(McpError::InvalidArgs(
                    "Parameter 'resume_slot_id' requires 'start_offset'".to_string(),
                ));
            }
            if let SearchScope::ExplicitSlots(ids) = scope {
                if !ids.contains(&rid) {
                    return Err(McpError::InvalidArgs(format!(
                        "resume_slot_id '{}' is not in 'slot_ids'",
                        rid
                    )));
                }
            }
        }
        return Ok(());
    }
    if resume_slot_id.is_some() {
        return Err(McpError::InvalidArgs(
            "Parameter 'resume_slot_id' is only supported for multi-slot search".to_string(),
        ));
    }
    if let (Some(start), Some(end)) = (start_offset, end_offset) {
        let inverted = match direction {
            SearchDirection::Forward => end < start,
            SearchDirection::Backward => end > start,
        };
        if inverted {
            return Err(McpError::InvalidArgs(format!(
                "Inverted search range: start_offset={} end_offset={} for direction='{}'",
                start,
                end,
                direction.as_str()
            )));
        }
    }
    Ok(())
}

fn parse_search_budget(
    args: &serde_json::Value,
    mcp_config: &McpConfig,
) -> Result<SearchBudget, McpError> {
    let max_matches = match parse_optional_u64(args, "max_matches")? {
        Some(0) => {
            return Err(McpError::InvalidArgs(
                "Parameter 'max_matches' must be >= 1".to_string(),
            ));
        }
        Some(v) => v.min(MAX_MCP_SEARCH_MATCHES as u64) as usize,
        None => mcp_config
            .default_search_max_matches
            .clamp(1, MAX_MCP_SEARCH_MATCHES),
    };
    let max_scan_bytes =
        parse_optional_u64(args, "max_scan_bytes")?.unwrap_or(DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES);
    let timeout_ms =
        parse_optional_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_MCP_SEARCH_TIMEOUT_MS);
    Ok(SearchBudget {
        max_matches,
        max_scan_bytes,
        timeout_ms,
        chunk_bytes: DEFAULT_STREAM_CHUNK_BYTES,
        overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
        include_preview: false,
    })
}

pub(crate) fn parse_search_tool_args(
    args: &serde_json::Value,
    mcp_config: &McpConfig,
) -> Result<ParsedSearchToolArgs, McpError> {
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| McpError::InvalidArgs("Missing query parameter".to_string()))?;
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .ok_or_else(|| McpError::InvalidArgs("Missing mode parameter".to_string()))?;
    let literal = parse_optional_bool(args, "literal")?.unwrap_or(false);
    let case_insensitive = parse_optional_bool(args, "case_insensitive")?;
    let query_options = parse_search_mode(query, mode, literal, case_insensitive)?;
    let from_cursor = parse_optional_bool(args, "from_cursor")?.unwrap_or(false);

    let direction = match parse_optional_str(args, "direction")? {
        Some(raw) => SearchDirection::parse(raw).ok_or_else(|| {
            McpError::InvalidArgs(format!(
                "Invalid direction '{}': expected 'forward' or 'backward'",
                raw
            ))
        })?,
        None => SearchDirection::Forward,
    };
    let slot_id = parse_optional_slot_id(args)?;
    let slot_ids = parse_optional_slot_id_list(args, "slot_ids")?;
    let scope = resolve_search_scope(parse_optional_str(args, "scope")?, slot_id, slot_ids)?;
    let resume_slot_id = parse_optional_slot_id_key(args, "resume_slot_id")?;
    let start_offset = parse_optional_offset_or_size(args, "start_offset")?;
    let end_offset = parse_optional_offset_or_size(args, "end_offset")?;
    validate_search_bounds(&scope, direction, from_cursor, resume_slot_id, start_offset, end_offset)?;
    let budget = parse_search_budget(args, mcp_config)?;
    let context_bytes = match parse_optional_u64(args, "context_bytes")? {
        Some(v) if v <= MAX_SEARCH_CONTEXT_BYTES as u64 => v as usize,
        Some(_) => {
            return Err(McpError::InvalidArgs(format!(
                "Parameter 'context_bytes' must be between 0 and {}",
                MAX_SEARCH_CONTEXT_BYTES
            )));
        }
        None => 0,
    };

    Ok(ParsedSearchToolArgs {
        query: query.to_string(),
        mode: mode.to_string(),
        query_options,
        from_cursor,
        direction,
        scope,
        slot_id,
        resume_slot_id,
        start_offset,
        end_offset,
        budget,
        context_bytes,
    })
}

pub(crate) struct ParsedCompareToolArgs {
    pub slot_a: SlotId,
    pub slot_b: SlotId,
    pub offset_a: u64,
    pub offset_b: u64,
    pub len_a: Option<u64>,
    pub len_b: Option<u64>,
    pub budget: DiffBudget,
}

pub(crate) fn parse_compare_slots_args(
    args: &serde_json::Value,
    mcp_config: &McpConfig,
) -> Result<ParsedCompareToolArgs, McpError> {
    let slot_a = parse_optional_slot_id_key(args, "slot_a")?
        .ok_or_else(|| McpError::InvalidArgs("Missing required 'slot_a' parameter".to_string()))?;
    let slot_b = parse_optional_slot_id_key(args, "slot_b")?
        .ok_or_else(|| McpError::InvalidArgs("Missing required 'slot_b' parameter".to_string()))?;
    let offset_a = parse_optional_offset_or_size(args, "offset_a")?.unwrap_or(0);
    let offset_b = parse_optional_offset_or_size(args, "offset_b")?.unwrap_or(0);
    let len_a = parse_optional_offset_or_size(args, "len_a")?;
    let len_b = parse_optional_offset_or_size(args, "len_b")?;
    let max_diffs = match parse_optional_u64(args, "max_diffs")? {
        Some(0) => {
            return Err(McpError::InvalidArgs(
                "Parameter 'max_diffs' must be >= 1".to_string(),
            ));
        }
        Some(v) => v.min(MAX_MCP_DIFF_RUNS as u64) as usize,
        None => mcp_config
            .default_diff_max_diffs
            .clamp(1, MAX_MCP_DIFF_RUNS),
    };
    let max_scan_bytes =
        parse_optional_u64(args, "max_scan_bytes")?.unwrap_or(DEFAULT_MCP_DIFF_MAX_SCAN_BYTES);
    let timeout_ms = parse_optional_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_MCP_DIFF_TIMEOUT_MS);
    let preview_bytes = match parse_optional_u64(args, "preview_bytes")? {
        Some(v) if v <= MAX_DIFF_PREVIEW_BYTES as u64 => v as usize,
        Some(_) => {
            return Err(McpError::InvalidArgs(format!(
                "Parameter 'preview_bytes' must be between 0 and {}",
                MAX_DIFF_PREVIEW_BYTES
            )));
        }
        None => DEFAULT_DIFF_PREVIEW_BYTES,
    };
    Ok(ParsedCompareToolArgs {
        slot_a,
        slot_b,
        offset_a,
        offset_b,
        len_a,
        len_b,
        budget: DiffBudget {
            max_diffs,
            max_scan_bytes,
            timeout_ms,
            chunk_bytes: DEFAULT_DIFF_CHUNK_BYTES,
            preview_bytes,
        },
    })
}

pub(crate) fn format_mcp_value_result(
    data: serde_json::Value,
    toon_buf: &mut String,
    include_structured: bool,
) -> serde_json::Value {
    toon_buf.clear();
    crate::toon::ToonWriter::new(toon_buf).write_json_value(&data);
    let text = toon_buf.trim_end_matches('\n').to_string();
    crate::toon::shrink_toon_scratch_if_oversized(toon_buf);
    format_mcp_tool_result(text, Some(data), include_structured)
}

pub(crate) fn append_indented_toon_section(result: &mut serde_json::Value, key: &str, body: &str) {
    let Some(text) = result
        .get_mut("content")
        .and_then(|c| c.get_mut(0))
        .and_then(|item| item.get_mut("text"))
        .and_then(|t| t.as_str().map(String::from))
    else {
        return;
    };
    let mut combined =
        String::with_capacity(text.len() + body.len() + key.len() + TOON_SECTION_OVERHEAD);
    combined.push_str(&text);
    combined.push('\n');
    combined.push_str(key);
    combined.push_str(":\n");
    for line in body.lines() {
        combined.push_str("  ");
        combined.push_str(line);
        combined.push('\n');
    }
    let trimmed = combined.trim_end_matches('\n').to_string();
    if let Some(slot) = result
        .get_mut("content")
        .and_then(|c| c.get_mut(0))
        .and_then(|item| item.get_mut("text"))
    {
        *slot = serde_json::Value::String(trimmed);
    }
}

pub(crate) fn format_mcp_tool_result(
    text: String,
    structured: Option<serde_json::Value>,
    include_structured: bool,
) -> serde_json::Value {
    let mut result = serde_json::json!({
        "content": [{ "type": "text", "text": text }]
    });
    if include_structured {
        if let Some(data) = structured {
            if let Some(obj) = result.as_object_mut() {
                obj.insert("structuredContent".to_string(), data);
            }
        }
    }
    result
}
