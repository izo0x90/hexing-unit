//! JSON Schema builders, argument parsers, and DTO formatters for core MCP tools.

use crate::config::{DEFAULT_MCP_SEARCH_MAX_MATCHES, MAX_MCP_SEARCH_MATCHES};
use crate::mcp::McpError;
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
                    "cols": { "type": "integer", "minimum": 1, "description": "Optional column/width override for this read" },
                    "rows": { "type": "integer", "minimum": 1, "description": "Optional row/height override for this read" }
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
                    "cols": { "type": "integer", "minimum": 1, "description": "Optional column/width override" },
                    "rows": { "type": "integer", "minimum": 1, "description": "Optional row/height override" },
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
            "description": "Runs a bounded synchronous text or hex byte-pattern search over the Focus Slot (or specified Ambient slot_id).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search pattern (regex/text for mode='text', hex bytes for mode='hex')" },
                    "mode": { "type": "string", "enum": ["text", "hex"], "description": "Search interpretation mode: 'text' or 'hex'" },
                    "slot_id": slot_prop,
                    "start_offset": { "type": "integer", "minimum": 0, "description": "Byte offset to begin searching forward from (defaults to target slot cursor)" },
                    "max_matches": { "type": "integer", "minimum": 1, "maximum": MAX_MCP_SEARCH_MATCHES, "default": DEFAULT_MCP_SEARCH_MAX_MATCHES, "description": "Maximum matches to return (capped at 50)" }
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
