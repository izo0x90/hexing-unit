//! JSON Schema builders, strict argument parsers, and DTO formatters for core MCP tools.

use std::collections::HashSet;

use crate::config::{
    DEFAULT_DIFF_CHUNK_BYTES, DEFAULT_DIFF_PREVIEW_BYTES, DEFAULT_MCP_COLS,
    DEFAULT_MCP_DIFF_MAX_RUNS, DEFAULT_MCP_DIFF_MAX_SCAN_BYTES, DEFAULT_MCP_DIFF_TIMEOUT_MS,
    DEFAULT_MCP_ROWS, DEFAULT_MCP_SEARCH_MAX_MATCHES, DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES,
    DEFAULT_MCP_SEARCH_TIMEOUT_MS, DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES,
    MAX_CROSS_SLOT_TARGETS, MAX_DIFF_PREVIEW_BYTES, MAX_MCP_COLS, MAX_MCP_DIFF_RUNS, MAX_MCP_ROWS,
    MAX_MCP_SEARCH_MATCHES, MAX_MCP_VIEWPORT_BYTES,
};
use crate::cross_slot::{CrossSlotSearchResult, SearchScope};
use crate::diff_stream::{DiffBudget, StreamDiffResult};
use crate::toon::encode_hex_lower;
use crate::mcp::McpError;
use crate::search::{ParsedSearchQuery, QueryMode};
use crate::search_stream::{SearchBudget, SearchDirection, StreamSearchResult};
use crate::slots::{OpenSlotResult, PinId, PinSummary, SlotId, SlotMetadata};

pub(crate) fn is_core_tool_name(name: &str) -> bool {
    matches!(
        name,
        "read_viewport"
            | "list_available_views"
            | "set_view_mode"
            | "navigate_offset"
            | "open_file"
            | "file_info"
            | "search"
            | "list_slots"
            | "close_slot"
            | "pin_region"
            | "unpin_region"
            | "compare_slots"
    )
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
    let eff_cols = cols.unwrap_or(DEFAULT_MCP_COLS);
    let eff_rows = rows.unwrap_or(DEFAULT_MCP_ROWS);
    let total = eff_cols.saturating_mul(eff_rows);
    if total > MAX_MCP_VIEWPORT_BYTES {
        return Err(McpError::InvalidArgs(format!(
            "Viewport cols * rows ({}) exceeds maximum of {} bytes",
            total, MAX_MCP_VIEWPORT_BYTES
        )));
    }
    Ok((cols, rows))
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
                    "offset": { "type": "integer", "minimum": 0, "description": "Absolute byte offset in the file" },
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

pub(crate) fn core_session_tool_schemas() -> Vec<serde_json::Value> {
    let slot_prop = slot_id_schema_prop();
    vec![
        serde_json::json!({
            "name": "open_file",
            "description": "Opens a file within the workspace into a Focus or Ambient slot, reusing existing canonical paths and applying optional backing overrides.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute or workspace-relative file path to open" },
                    "offset": { "type": "integer", "minimum": 0, "description": "Optional byte offset (preserves saved cursor when omitted on reuse)" },
                    "backing": { "type": "string", "enum": ["auto", "snapshot", "heap", "mmap", "pread"], "description": "Optional backing mode override" },
                    "preload": { "type": "boolean", "description": "Optional non-blocking mmap warmup hint" },
                    "focus": { "type": "boolean", "default": true, "description": "If true (default), focus this slot; if false, open as an Ambient slot" }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "file_info",
            "description": "Returns metadata for the Focus Slot (or specified slot_id): path, size, backing, staleness, RAM usage, pins, cursor, and status.",
            "inputSchema": {
                "type": "object",
                "properties": { "slot_id": slot_prop.clone() },
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "search",
            "description": "Runs a resumable directional streaming SIMD text or hex search over a single slot, an explicit list of slot_ids, or all open slots. Supports optional range clamping (end_offset) for single-slot search and multi-slot pagination (resume_slot_id + start_offset), with live MCP progress and cancellation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search pattern (regex/text for mode='text', hex bytes for mode='hex')" },
                    "mode": { "type": "string", "enum": ["text", "hex"], "description": "Search interpretation mode: 'text' or 'hex'" },
                    "scope": { "type": "string", "enum": ["slot", "slots", "all_slots"], "default": "slot", "description": "Target scope: 'slot' (single slot, default), 'slots' (explicit slot_ids), or 'all_slots' (all open slots in ascending slot_id order)" },
                    "slot_id": slot_prop,
                    "slot_ids": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_CROSS_SLOT_TARGETS,
                        "items": { "type": ["string", "integer"] },
                        "description": "Explicit ordered list of unique slot_ids to scan (mutually exclusive with slot_id)"
                    },
                    "resume_slot_id": { "type": ["string", "integer"], "description": "Multi-slot pagination cursor: slot_id to resume from (requires start_offset and multi-slot scope)" },
                    "start_offset": { "type": "integer", "minimum": 0, "description": "Byte offset to begin scanning from (defaults to target slot cursor on single-slot without end_offset, or 0/EOF on multi-slot and range-clamped searches)" },
                    "end_offset": { "type": "integer", "minimum": 0, "description": "Optional bound offset for single-slot range search (exclusive upper bound forward, inclusive lower bound backward)" },
                    "direction": { "type": "string", "enum": ["forward", "backward"], "default": "forward", "description": "Scan direction from start_offset: 'forward' (default) or 'backward'" },
                    "max_matches": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_SEARCH_MATCHES, "default": DEFAULT_MCP_SEARCH_MAX_MATCHES, "description": "Maximum matches to return per slice (capped at 50)" },
                    "max_scan_bytes": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES, "description": "Byte budget per slice (default 256 MiB; 0 = unlimited). Resume from next_offset (and next_slot_id for multi-slot) when done=false." },
                    "timeout_ms": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_TIMEOUT_MS, "description": "Wall-clock time budget in milliseconds per slice (default 5000ms; 0 = unlimited)." }
                },
                "required": ["query", "mode"],
                "additionalProperties": false
            }
        }),
    ]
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
                "offset_a": { "type": "integer", "minimum": 0, "default": 0, "description": "Starting byte offset in slot_a (default 0)" },
                "offset_b": { "type": "integer", "minimum": 0, "default": 0, "description": "Starting byte offset in slot_b (default 0)" },
                "len_a": { "type": "integer", "minimum": 0, "description": "Optional byte length limit for slot_a (defaults to remaining bytes to EOF)" },
                "len_b": { "type": "integer", "minimum": 0, "description": "Optional byte length limit for slot_b (defaults to remaining bytes to EOF)" },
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
                    "offset": { "type": "integer", "minimum": 0, "description": "Start byte offset to pin" },
                    "len": { "type": "integer", "minimum": 1, "description": "Number of bytes to pin into private RAM" },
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
    schemas
}

pub(crate) fn format_slot_metadata_json(meta: &SlotMetadata) -> serde_json::Value {
    serde_json::json!({
        "slot_id": meta.id.to_string(),
        "focused": meta.focused,
        "path": meta.path.display().to_string(),
        "backing": meta.backing.as_str(),
        "file_size": meta.file_size,
        "cursor_offset": meta.cursor_offset,
        "view_id": meta.view_id,
        "ram_bytes": meta.ram_bytes,
        "pinned_bytes": meta.pinned_bytes,
        "pin_count": meta.pin_count,
        "stale": meta.stale,
        "is_derived": meta.is_derived,
    })
}

pub(crate) fn format_open_file_json(
    opened: &OpenSlotResult,
    opened_path: &str,
    view_id: &str,
    engine_status: &str,
) -> serde_json::Value {
    let evicted: Vec<String> = opened.evicted_slots.iter().map(|id| id.to_string()).collect();
    serde_json::json!({
        "status": "ok",
        "slot_id": opened.slot_id.to_string(),
        "reused": opened.reused,
        "focused": opened.focused,
        "backing": opened.backing.as_str(),
        "file_path": opened_path,
        "file_size": opened.file_size,
        "cursor_offset": opened.cursor_offset,
        "active_view": view_id,
        "stale": opened.stale,
        "evicted_slots": evicted,
        "engine_status": engine_status,
    })
}

pub(crate) fn format_pins_json(pins: &[PinSummary]) -> Vec<serde_json::Value> {
    pins.iter()
        .map(|p| {
            serde_json::json!({
                "pin_id": p.id.to_string(),
                "offset": p.offset,
                "len": p.len,
                "label": p.label,
                "stale": p.stale,
            })
        })
        .collect()
}

pub(crate) fn format_empty_file_info_json(
    workspace_root: &str,
    active_view: &str,
    cursor_offset: u64,
    buffer_capacity: usize,
    status: &str,
) -> serde_json::Value {
    serde_json::json!({
        "file_open": false,
        "slot_id": serde_json::Value::Null,
        "focused": false,
        "backing": serde_json::Value::Null,
        "stale": false,
        "is_derived": false,
        "ram_bytes": 0,
        "pinned_bytes": 0,
        "pins": [],
        "file_path": serde_json::Value::Null,
        "workspace_root": workspace_root,
        "file_size": serde_json::Value::Null,
        "active_view": active_view,
        "cursor_offset": cursor_offset,
        "viewport_start": serde_json::Value::Null,
        "viewport_end": serde_json::Value::Null,
        "buffer_capacity": buffer_capacity,
        "status": status,
    })
}

pub(crate) fn format_open_file_info_json(
    summary: &SlotMetadata,
    workspace_root: &str,
    vp_start: u64,
    vp_end: u64,
    buf_cap: usize,
    status: &str,
) -> serde_json::Value {
    let mut obj = serde_json::json!({
        "file_open": true,
        "slot_id": summary.id.to_string(),
        "focused": summary.focused,
        "backing": summary.backing.as_str(),
        "stale": summary.stale,
        "is_derived": summary.is_derived,
        "ram_bytes": summary.ram_bytes,
        "pinned_bytes": summary.pinned_bytes,
        "pins": format_pins_json(&summary.pins),
        "file_path": summary.path.display().to_string(),
        "workspace_root": workspace_root,
        "file_size": summary.file_size,
        "active_view": summary.view_id,
        "cursor_offset": summary.cursor_offset,
        "viewport_start": vp_start,
        "viewport_end": vp_end,
        "buffer_capacity": buf_cap,
        "status": status,
    });
    if let (Some(map), Some(origin)) = (obj.as_object_mut(), summary.origin.as_ref()) {
        map.insert(
            "origin".to_string(),
            serde_json::json!({
                "producer": origin.producer,
                "source_slot": origin.source_slot.map(|s| s.to_string()),
                "source_start": origin.source_range.map(|r| r.start),
                "source_end": origin.source_range.and_then(|r| r.end),
            }),
        );
    }
    obj
}

pub(crate) fn format_stream_search_output(
    slot_id: SlotId,
    query: &str,
    mode: &str,
    result: &StreamSearchResult,
) -> serde_json::Value {
    let mut matches_json = Vec::with_capacity(result.matches.len());
    for m in &result.matches {
        let len = m.end.saturating_sub(m.start);
        matches_json.push(serde_json::json!({
            "offset": m.start,
            "length": len,
            "end": m.end,
        }));
    }
    serde_json::json!({
        "slot_id": slot_id.to_string(),
        "query": query,
        "mode": mode,
        "direction": result.direction.as_str(),
        "start_offset": result.start_offset,
        "scanned_from": result.scanned_from,
        "scanned_to": result.scanned_to,
        "next_offset": result.next_offset,
        "stop_reason": result.stop_reason.as_str(),
        "done": result.done,
        "match_count": result.matches.len(),
        "truncated": !result.done,
        "matches": matches_json,
    })
}

pub(crate) fn format_cross_slot_search_output(
    scope_name: &str,
    query: &str,
    mode: &str,
    result: &CrossSlotSearchResult,
) -> serde_json::Value {
    let mut matches_json = Vec::with_capacity(result.matches.len());
    for m in &result.matches {
        let len = m.matched.end.saturating_sub(m.matched.start);
        matches_json.push(serde_json::json!({
            "slot_id": m.slot_id.to_string(),
            "offset": m.matched.start,
            "length": len,
            "end": m.matched.end,
        }));
    }
    let to_strs = |ids: &[SlotId]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    serde_json::json!({
        "scope": scope_name,
        "query": query,
        "mode": mode,
        "direction": result.direction.as_str(),
        "slots_scanned": to_strs(&result.slots_scanned),
        "slots_completed": to_strs(&result.slots_completed),
        "slots_remaining": to_strs(&result.slots_remaining),
        "next_slot_id": result.next_slot_id.map(|id| id.to_string()),
        "next_offset": result.next_offset,
        "bytes_scanned": result.bytes_scanned,
        "stop_reason": result.stop_reason.as_str(),
        "done": result.done,
        "match_count": result.matches.len(),
        "truncated": !result.done,
        "matches": matches_json,
    })
}

pub(crate) fn format_stream_diff_output(
    slot_a: SlotId,
    slot_b: SlotId,
    result: &StreamDiffResult,
) -> serde_json::Value {
    let mut diffs_json = Vec::with_capacity(result.diffs.len());
    for d in &result.diffs {
        diffs_json.push(serde_json::json!({
            "offset_a": d.offset_a,
            "offset_b": d.offset_b,
            "length": d.len,
            "hex_a": encode_hex_lower(&d.preview_a),
            "hex_b": encode_hex_lower(&d.preview_b),
        }));
    }
    serde_json::json!({
        "slot_a": slot_a.to_string(),
        "slot_b": slot_b.to_string(),
        "file_size_a": result.file_size_a,
        "file_size_b": result.file_size_b,
        "start_offset_a": result.start_offset_a,
        "start_offset_b": result.start_offset_b,
        "bytes_compared": result.bytes_compared,
        "next_offset_a": result.next_offset_a,
        "next_offset_b": result.next_offset_b,
        "remaining_len_a": result.remaining_len_a,
        "remaining_len_b": result.remaining_len_b,
        "tail_a_bytes": result.tail_a_bytes,
        "tail_b_bytes": result.tail_b_bytes,
        "equal": result.equal,
        "open_run_split": result.open_run_split,
        "stop_reason": result.stop_reason.as_str(),
        "done": result.done,
        "diff_count": result.diffs.len(),
        "diffs": diffs_json,
    })
}

pub(crate) fn parse_search_mode(query: &str, mode: &str) -> Result<QueryMode, McpError> {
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
    ParsedSearchQuery::parse_with_mode(query, query_mode)
        .map_err(|e| McpError::InvalidArgs(format!("Invalid search pattern: {}", e)))?;
    Ok(query_mode)
}

pub(crate) struct ParsedSearchToolArgs {
    pub query: String,
    pub mode: String,
    pub query_mode: QueryMode,
    pub direction: SearchDirection,
    pub scope: SearchScope,
    pub slot_id: Option<SlotId>,
    pub resume_slot_id: Option<SlotId>,
    pub start_offset: Option<u64>,
    pub end_offset: Option<u64>,
    pub budget: SearchBudget,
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
    resume_slot_id: Option<SlotId>,
    start_offset: Option<u64>,
    end_offset: Option<u64>,
) -> Result<(), McpError> {
    let is_multi = !matches!(scope, SearchScope::FocusSlot);
    if is_multi {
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

pub(crate) fn parse_search_tool_args(
    args: &serde_json::Value,
) -> Result<ParsedSearchToolArgs, McpError> {
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| McpError::InvalidArgs("Missing query parameter".to_string()))?;
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .ok_or_else(|| McpError::InvalidArgs("Missing mode parameter".to_string()))?;
    let query_mode = parse_search_mode(query, mode)?;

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
    let start_offset = parse_optional_u64(args, "start_offset")?;
    let end_offset = parse_optional_u64(args, "end_offset")?;
    validate_search_bounds(&scope, direction, resume_slot_id, start_offset, end_offset)?;

    let max_matches = match parse_optional_u64(args, "max_matches")? {
        Some(0) => {
            return Err(McpError::InvalidArgs(
                "Parameter 'max_matches' must be >= 1".to_string(),
            ));
        }
        Some(v) => v.min(MAX_MCP_SEARCH_MATCHES as u64) as usize,
        None => DEFAULT_MCP_SEARCH_MAX_MATCHES,
    };
    let max_scan_bytes =
        parse_optional_u64(args, "max_scan_bytes")?.unwrap_or(DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES);
    let timeout_ms =
        parse_optional_u64(args, "timeout_ms")?.unwrap_or(DEFAULT_MCP_SEARCH_TIMEOUT_MS);

    Ok(ParsedSearchToolArgs {
        query: query.to_string(),
        mode: mode.to_string(),
        query_mode,
        direction,
        scope,
        slot_id,
        resume_slot_id,
        start_offset,
        end_offset,
        budget: SearchBudget {
            max_matches,
            max_scan_bytes,
            timeout_ms,
            chunk_bytes: DEFAULT_STREAM_CHUNK_BYTES,
            overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
            include_preview: false,
        },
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
) -> Result<ParsedCompareToolArgs, McpError> {
    let slot_a = parse_optional_slot_id_key(args, "slot_a")?
        .ok_or_else(|| McpError::InvalidArgs("Missing required 'slot_a' parameter".to_string()))?;
    let slot_b = parse_optional_slot_id_key(args, "slot_b")?
        .ok_or_else(|| McpError::InvalidArgs("Missing required 'slot_b' parameter".to_string()))?;
    let offset_a = parse_optional_u64(args, "offset_a")?.unwrap_or(0);
    let offset_b = parse_optional_u64(args, "offset_b")?.unwrap_or(0);
    let len_a = parse_optional_u64(args, "len_a")?;
    let len_b = parse_optional_u64(args, "len_b")?;
    let max_diffs = match parse_optional_u64(args, "max_diffs")? {
        Some(0) => {
            return Err(McpError::InvalidArgs(
                "Parameter 'max_diffs' must be >= 1".to_string(),
            ));
        }
        Some(v) => v.min(MAX_MCP_DIFF_RUNS as u64) as usize,
        None => DEFAULT_MCP_DIFF_MAX_RUNS,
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

pub(crate) fn parse_plugin_tool_schemas(raw_schema: &str) -> Vec<serde_json::Value> {
    let trimmed = raw_schema.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let entries = match parsed {
        serde_json::Value::Array(arr) => arr,
        serde_json::Value::Object(mut map) => match map.remove("tools") {
            Some(serde_json::Value::Array(arr)) => arr,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .filter(|entry| {
            entry
                .get("name")
                .and_then(|v| v.as_str())
                .map(|n| !n.is_empty())
                .unwrap_or(false)
        })
        .collect()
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
    let mut combined = String::with_capacity(text.len() + body.len() + key.len() + 32);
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
