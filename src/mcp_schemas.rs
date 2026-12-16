//! JSON Schema builders, strict argument parsers, and DTO formatters for core MCP tools.

use crate::config::{
    DEFAULT_MCP_COLS, DEFAULT_MCP_ROWS, DEFAULT_MCP_SEARCH_MAX_MATCHES,
    DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES, DEFAULT_MCP_SEARCH_TIMEOUT_MS,
    DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES, MAX_MCP_COLS, MAX_MCP_ROWS,
    MAX_MCP_SEARCH_MATCHES, MAX_MCP_VIEWPORT_BYTES,
};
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
    )
}

fn slot_id_schema_prop() -> serde_json::Value {
    serde_json::json!({
        "type": ["string", "integer"],
        "description": "Optional target slot_id (e.g. 's1' or 1). Defaults to the active Focus Slot."
    })
}

/// Parses an optional `slot_id` parameter (`"s1"`, `"1"`, or positive integer) from MCP args.
pub fn parse_optional_slot_id(args: &serde_json::Value) -> Result<Option<SlotId>, McpError> {
    let Some(val) = args.get("slot_id") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    if let Some(s) = val.as_str() {
        return SlotId::parse(s)
            .map(Some)
            .ok_or_else(|| McpError::InvalidArgs(format!("Invalid slot_id '{}'", s)));
    }
    if let Some(n) = val.as_u64() {
        if n > 0 {
            return Ok(Some(SlotId(n)));
        }
    }
    Err(McpError::InvalidArgs(
        "slot_id must be a positive integer or string like 's1'".to_string(),
    ))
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
    val.as_u64()
        .map(Some)
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be a non-negative integer", key)))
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
            "description": "Runs a resumable directional streaming SIMD text or hex search over the Focus Slot (or specified Ambient slot_id). Returns scanned bounds, stop_reason, done, and next_offset for multi-slice pagination, with live MCP progress/cancellation support.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search pattern (regex/text for mode='text', hex bytes for mode='hex')" },
                    "mode": { "type": "string", "enum": ["text", "hex"], "description": "Search interpretation mode: 'text' or 'hex'" },
                    "slot_id": slot_prop,
                    "start_offset": { "type": "integer", "minimum": 0, "description": "Byte offset to begin scanning from (defaults to target slot cursor)" },
                    "direction": { "type": "string", "enum": ["forward", "backward"], "default": "forward", "description": "Scan direction from start_offset: 'forward' (default) or 'backward'" },
                    "max_matches": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_SEARCH_MATCHES, "default": DEFAULT_MCP_SEARCH_MAX_MATCHES, "description": "Maximum matches to return per slice (capped at 50)" },
                    "max_scan_bytes": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES, "description": "Byte budget per slice (default 256 MiB; 0 = unlimited). Resume from next_offset when done=false." },
                    "timeout_ms": { "type": "integer", "minimum": 0, "default": DEFAULT_MCP_SEARCH_TIMEOUT_MS, "description": "Wall-clock time budget in milliseconds per slice (default 5000ms; 0 = unlimited)." }
                },
                "required": ["query", "mode"],
                "additionalProperties": false
            }
        }),
    ]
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
    serde_json::json!({
        "file_open": true,
        "slot_id": summary.id.to_string(),
        "focused": summary.focused,
        "backing": summary.backing.as_str(),
        "stale": summary.stale,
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
    })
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
    pub slot_id: Option<SlotId>,
    pub start_offset: Option<u64>,
    pub budget: SearchBudget,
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
    let start_offset = parse_optional_u64(args, "start_offset")?;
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
        slot_id,
        start_offset,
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
