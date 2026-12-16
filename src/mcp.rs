use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Arc;

use crate::backing::BackingMode;
use crate::config::{
    DEFAULT_MCP_COLS, DEFAULT_MCP_ROWS, DEFAULT_MCP_SEARCH_CHUNK_SIZE,
    DEFAULT_MCP_SEARCH_MAX_MATCHES, JSONRPC_ERR_INVALID_PARAMS, JSONRPC_ERR_METHOD_NOT_FOUND,
    JSONRPC_ERR_PARSE, MAX_MCP_SEARCH_MATCHES, MCP_PROTOCOL_VERSION_DEFAULT,
    MCP_PROTOCOL_VERSION_STRUCTURED, MCP_TOON_INSTRUCTIONS, TRANSFORMER_ID_HEX_SYMBOL,
    TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::engine::{EngineStatus, FileEngine};
use crate::mcp_schemas::{
    core_host_tool_schemas, format_empty_file_info_json, format_open_file_info_json,
    format_open_file_json, format_slot_metadata_json, is_core_tool_name, parse_optional_pin_id,
};
use crate::plugin::{NativePlugin, PluginManager};
use crate::slots::SlotId;

pub use crate::mcp_schemas::parse_optional_slot_id;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpError {
    UnknownTool(String),
    InvalidArgs(String),
    ExecutionFailed(String),
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            McpError::UnknownTool(msg) => write!(f, "Unknown tool: {}", msg),
            McpError::InvalidArgs(msg) => write!(f, "Invalid args: {}", msg),
            McpError::ExecutionFailed(msg) => write!(f, "Execution failed: {}", msg),
        }
    }
}

impl std::error::Error for McpError {}

pub trait McpViewComponent: Send + Sync {
    /// Unique view identifier matching its paired ViewTransformer (e.g., "core.hex_symbol", "core.plain_text").
    fn view_id(&self) -> &str;

    /// Generates the TOON table representation of the viewport state for LLM agent context windows.
    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str;

    /// Exposes JSON Schemas for view-specific MCP tools.
    fn tool_schemas(&self) -> Vec<serde_json::Value>;

    /// Executes a view-specific MCP tool call requested by an AI client with live engine context.
    fn invoke_tool(
        &mut self,
        engine: &FileEngine,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError>;
}

pub struct HexMcpComponent;

impl McpViewComponent for HexMcpComponent {
    fn view_id(&self) -> &str {
        TRANSFORMER_ID_HEX_SYMBOL
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    fn invoke_tool(
        &mut self,
        _engine: &FileEngine,
        tool_name: &str,
        _args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        Err(McpError::UnknownTool(tool_name.to_string()))
    }
}

pub struct PlainTextMcpComponent;

impl McpViewComponent for PlainTextMcpComponent {
    fn view_id(&self) -> &str {
        TRANSFORMER_ID_PLAIN_TEXT
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    fn invoke_tool(
        &mut self,
        _engine: &FileEngine,
        tool_name: &str,
        _args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        Err(McpError::UnknownTool(tool_name.to_string()))
    }
}

/// Sanitizes a plugin identifier to conform to strict MCP tool-name characters `[a-zA-Z0-9_-]`.
pub fn sanitize_plugin_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn parse_plugin_tool_schemas(raw_schema: &str) -> Vec<serde_json::Value> {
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

/// MCP frontend adapter wrapping a loaded C-ABI `NativePlugin`.
pub struct PluginMcpView {
    pub plugin: Arc<NativePlugin>,
    toon_buf: String,
}

impl PluginMcpView {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        Self {
            plugin,
            toon_buf: String::new(),
        }
    }

    fn tool_prefix(&self) -> String {
        format!("{}__", sanitize_plugin_id(&self.plugin.descriptor.id))
    }
}

impl McpViewComponent for PluginMcpView {
    fn view_id(&self) -> &str {
        &self.plugin.descriptor.id
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        let prefix = self.tool_prefix();
        parse_plugin_tool_schemas(&self.plugin.descriptor.mcp_tool_json_schema)
            .into_iter()
            .filter_map(|mut schema| {
                let raw_name = schema.get("name")?.as_str()?.to_string();
                let sanitized_raw = sanitize_plugin_id(&raw_name);
                if let Some(obj) = schema.as_object_mut() {
                    obj.insert(
                        "name".to_string(),
                        serde_json::Value::String(format!("{}{}", prefix, sanitized_raw)),
                    );
                }
                Some(schema)
            })
            .collect()
    }

    fn invoke_tool(
        &mut self,
        engine: &FileEngine,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let prefix = self.tool_prefix();
        let raw_name = tool_name
            .strip_prefix(&prefix)
            .ok_or_else(|| McpError::UnknownTool(tool_name.to_string()))?;

        let declared = parse_plugin_tool_schemas(&self.plugin.descriptor.mcp_tool_json_schema);
        let matched_raw = declared
            .iter()
            .filter_map(|s| s.get("name").and_then(|v| v.as_str()))
            .find(|n| sanitize_plugin_id(n) == raw_name)
            .ok_or_else(|| McpError::UnknownTool(tool_name.to_string()))?;

        let args_json =
            serde_json::to_string(&args).map_err(|e| McpError::InvalidArgs(e.to_string()))?;
        let slot_id = parse_optional_slot_id(&args)?;
        let (bytes, cursor_offset) = if let Some(sid) = slot_id {
            let slot = engine
                .slots
                .resolve_target(Some(sid))
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
            (slot.active_viewport_bytes(), slot.cursor_offset)
        } else {
            let bytes = engine
                .slots
                .focus_slot_ref()
                .map(|slot| slot.active_viewport_bytes())
                .unwrap_or(&[]);
            (bytes, engine.cursor_offset)
        };

        let output = self
            .plugin
            .invoke_tool_with_bytes(bytes, cursor_offset, matched_raw, &args_json)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        match serde_json::from_str::<serde_json::Value>(&output) {
            Ok(val @ (serde_json::Value::Object(_) | serde_json::Value::Array(_))) => {
                Ok(format_mcp_value_result(val, &mut self.toon_buf, true))
            }
            _ => Ok(format_mcp_tool_result(output, None, false)),
        }
    }
}

fn format_mcp_value_result(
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

fn append_indented_toon_section(result: &mut serde_json::Value, key: &str, body: &str) {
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

fn format_mcp_tool_result(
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

fn normalize_hex_query(raw: &str) -> Result<String, McpError> {
    let preprocessed = raw.replace(r"\x", " ").replace(r"\X", " ");
    let mut digits = String::new();
    for token in preprocessed.split(|c: char| c.is_whitespace() || c == ':' || c == ',') {
        if token.is_empty() {
            continue;
        }
        let cleaned = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if !cleaned.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(McpError::InvalidArgs(format!(
                "Invalid hex token '{}' in hex search query",
                token
            )));
        }
        digits.push_str(cleaned);
    }
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(McpError::InvalidArgs(
            "Hex search query must contain a non-empty even number of hex digits".to_string(),
        ));
    }
    let bytes = digits.as_bytes();
    let mut pairs = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks(2) {
        if let Ok(pair) = std::str::from_utf8(chunk) {
            pairs.push(pair.to_ascii_lowercase());
        }
    }
    Ok(pairs.join(" "))
}

fn is_hex_pair_sequence(query: &str) -> bool {
    let trimmed = query.trim();
    !trimmed.is_empty()
        && trimmed
            .split_whitespace()
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn prepare_search_query(query: &str, mode: &str) -> Result<String, McpError> {
    if query.is_empty() {
        return Err(McpError::InvalidArgs("Search query must not be empty".to_string()));
    }
    let effective = match mode {
        "hex" => normalize_hex_query(query)?,
        "text" => {
            if is_hex_pair_sequence(query) {
                format!("(?:){}", query)
            } else {
                query.to_string()
            }
        }
        _ => {
            return Err(McpError::InvalidArgs(format!(
                "Invalid search mode '{}': expected 'text' or 'hex'",
                mode
            )));
        }
    };
    crate::search::ParsedSearchQuery::parse(&effective)
        .map_err(|e| McpError::InvalidArgs(format!("Invalid search pattern: {}", e)))?;
    Ok(effective)
}

fn format_search_matches_output(
    slot_id: SlotId,
    query: &str,
    mode: &str,
    start_offset: u64,
    truncated: bool,
    matches: &[crate::search::GrepMatch],
) -> serde_json::Value {
    let mut matches_json = Vec::with_capacity(matches.len());
    for m in matches {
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
        "start_offset": start_offset,
        "match_count": matches.len(),
        "truncated": truncated,
        "matches": matches_json,
    })
}

fn format_engine_status(status: &EngineStatus) -> String {
    match status {
        EngineStatus::Ready => "Ready".to_string(),
        EngineStatus::Loading { target_offset } => format!("Loading (offset {})", target_offset),
        EngineStatus::Searching { query } => format!("Searching ({})", query),
        EngineStatus::ErrorBanner(err) => format!("Error: {}", err),
    }
}

/// Symmetrical counterpart to the human render_view that processes an agent stream request.
/// Returns the pre-formatted BAML-TOON style representation of the active view as a borrowed
/// `&str` with zero allocation.
pub fn mcp_agent_stream_request_with_bounds(
    engine: &mut FileEngine,
    cols: Option<usize>,
    rows: Option<usize>,
) -> Option<&str> {
    engine.active_view()?;
    let cols = cols.unwrap_or(DEFAULT_MCP_COLS);
    let rows = rows.unwrap_or(DEFAULT_MCP_ROWS);
    engine.transform_active_view(cols, rows);
    Some(engine.active_agent_representation())
}

pub fn mcp_agent_stream_request(engine: &mut FileEngine) -> Option<&str> {
    mcp_agent_stream_request_with_bounds(engine, None, None)
}

/// Universal MCP Server hosting core JSON-RPC tools and active view/plugin MCP tools
/// operating `FileEngine` in process isolation from TUI.
pub struct McpServer {
    pub engine: FileEngine,
    pub plugin_manager: PluginManager,
    pub active_view: Box<dyn McpViewComponent>,
    pub protocol_version: String,
    emit_structured_content: bool,
    toon_buf: String,
    pending_notifications: Vec<serde_json::Value>,
}

impl McpServer {
    pub fn new(engine: FileEngine, plugin_manager: PluginManager) -> Self {
        let initial_id = engine.transformer.id().to_string();
        let active_view = Self::build_component_for_manager(&plugin_manager, &initial_id)
            .unwrap_or_else(|_| Box::new(HexMcpComponent));
        Self {
            engine,
            plugin_manager,
            active_view,
            protocol_version: MCP_PROTOCOL_VERSION_DEFAULT.to_string(),
            emit_structured_content: false,
            toon_buf: String::new(),
            pending_notifications: Vec::new(),
        }
    }

    pub fn set_emit_structured_content(&mut self, enabled: bool) {
        self.emit_structured_content = enabled;
    }

    fn build_component_for_manager(
        plugin_manager: &PluginManager,
        view_id: &str,
    ) -> Result<Box<dyn McpViewComponent>, McpError> {
        if view_id == TRANSFORMER_ID_HEX_SYMBOL {
            return Ok(Box::new(HexMcpComponent));
        }
        if view_id == TRANSFORMER_ID_PLAIN_TEXT {
            return Ok(Box::new(PlainTextMcpComponent));
        }
        if let Some(plugin) = plugin_manager.get_native_plugin(view_id) {
            return Ok(Box::new(PluginMcpView::new(plugin)));
        }
        Err(McpError::ExecutionFailed(format!(
            "Unknown view ID: {}",
            view_id
        )))
    }

    pub fn create_mcp_component(&self, view_id: &str) -> Result<Box<dyn McpViewComponent>, McpError> {
        Self::build_component_for_manager(&self.plugin_manager, view_id)
    }

    fn supports_structured_content(&self) -> bool {
        self.emit_structured_content
            && self.protocol_version.as_str() >= MCP_PROTOCOL_VERSION_STRUCTURED
    }

    pub fn tool_schemas(&self) -> Vec<serde_json::Value> {
        let mut schemas = core_host_tool_schemas();
        for tool in self.active_view.tool_schemas() {
            let collides = tool
                .get("name")
                .and_then(|v| v.as_str())
                .map(is_core_tool_name)
                .unwrap_or(true);
            if !collides {
                schemas.push(tool);
            }
        }
        schemas
    }

    pub fn process_raw_line(&mut self, line: &str) -> Vec<serde_json::Value> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(req) => self.process_request(req),
            Err(err) => vec![serde_json::json!({
                "jsonrpc": "2.0",
                "id": serde_json::Value::Null,
                "error": {
                    "code": JSONRPC_ERR_PARSE,
                    "message": format!("Parse error: {}", err)
                }
            })],
        }
    }

    pub fn process_request(&mut self, req: serde_json::Value) -> Vec<serde_json::Value> {
        let Some(id) = req.get("id").cloned() else {
            return Vec::new();
        };
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| serde_json::json!({}));

        let primary = match method {
            "initialize" => self.handle_initialize(id, &params),
            "ping" => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": self.tool_schemas() }
            }),
            "tools/call" => self.handle_jsonrpc_tool_call(id, &params),
            _ => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": JSONRPC_ERR_METHOD_NOT_FOUND,
                    "message": format!("Method not found: {}", method)
                }
            }),
        };

        let mut out = vec![primary];
        out.append(&mut self.pending_notifications);
        out
    }

    fn handle_initialize(
        &mut self,
        id: serde_json::Value,
        params: &serde_json::Value,
    ) -> serde_json::Value {
        let negotiated = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(MCP_PROTOCOL_VERSION_DEFAULT);
        self.protocol_version = negotiated.to_string();
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": self.protocol_version,
                "capabilities": {
                    "tools": { "listChanged": true }
                },
                "serverInfo": {
                    "name": "hexing_unit",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": MCP_TOON_INSTRUCTIONS
            }
        })
    }

    fn handle_jsonrpc_tool_call(
        &mut self,
        id: serde_json::Value,
        params: &serde_json::Value,
    ) -> serde_json::Value {
        let Some(tool_name) = params.get("name").and_then(|v| v.as_str()) else {
            return serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": JSONRPC_ERR_INVALID_PARAMS,
                    "message": "Missing tool name parameter"
                }
            });
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));

        match self.handle_tool_call(tool_name, arguments) {
            Ok(mut res) => {
                if !self.supports_structured_content() {
                    if let Some(obj) = res.as_object_mut() {
                        obj.remove("structuredContent");
                    }
                }
                serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": res })
            }
            Err(McpError::UnknownTool(msg)) | Err(McpError::InvalidArgs(msg)) => {
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": JSONRPC_ERR_INVALID_PARAMS, "message": msg }
                })
            }
            Err(McpError::ExecutionFailed(msg)) => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true
                }
            }),
        }
    }

    pub fn run_stdio<R: BufRead, W: Write>(
        &mut self,
        reader: R,
        mut writer: W,
    ) -> std::io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            for message in self.process_raw_line(&line) {
                writeln!(writer, "{}", message)?;
            }
            writer.flush()?;
        }
        Ok(())
    }

    fn sync_active_mcp_view(&mut self) {
        let engine_view_id = self.engine.transformer.id().to_string();
        if self.active_view.view_id() != engine_view_id {
            if let Ok(component) = self.create_mcp_component(&engine_view_id) {
                self.active_view = component;
                self.pending_notifications.push(serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed"
                }));
            }
        }
    }

    fn render_formatted_slot_viewport(
        &mut self,
        slot_id: Option<SlotId>,
        cols: Option<usize>,
        rows: Option<usize>,
    ) -> Result<String, McpError> {
        let eff_cols = cols.unwrap_or(DEFAULT_MCP_COLS);
        let eff_rows = rows.unwrap_or(DEFAULT_MCP_ROWS);
        let resolved_id = self
            .engine
            .slots
            .resolve_target(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
            .id;
        let (view_id, toon_body, stale) = self
            .engine
            .render_slot_agent_view(Some(resolved_id), eff_cols, eff_rows)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let status_str = format_engine_status(self.engine.status());
        let slot_label = resolved_id.to_string();

        self.toon_buf.clear();
        {
            let mut writer = crate::toon::ToonWriter::new(&mut self.toon_buf);
            writer.write_field_str("slot_id", &slot_label);
            writer.write_field_str("status", &status_str);
            writer.write_field_str("view", &view_id);
            if stale {
                writer.write_field_bool("stale", true);
            }
        }
        self.toon_buf.push_str(&toon_body);
        let result = self.toon_buf.trim_end_matches('\n').to_string();
        crate::toon::shrink_toon_scratch_if_oversized(&mut self.toon_buf);
        Ok(result)
    }

    fn tool_read_viewport(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        let cols = args.get("cols").and_then(|v| v.as_u64()).map(|v| v as usize);
        let rows = args.get("rows").and_then(|v| v.as_u64()).map(|v| v as usize);
        let formatted = self.render_formatted_slot_viewport(slot_id, cols, rows)?;
        Ok(format_mcp_tool_result(formatted, None, false))
    }

    fn tool_list_available_views(&mut self) -> Result<serde_json::Value, McpError> {
        let descriptors = self.plugin_manager.available_views();
        let mut views_json = Vec::with_capacity(descriptors.len());
        for desc in descriptors {
            views_json.push(serde_json::json!({
                "id": desc.id,
                "name": desc.name,
                "description": desc.description,
            }));
        }
        let data = serde_json::json!({ "views": views_json });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_set_view_mode(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let view_id = args
            .get("view_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs("Missing view_id parameter".to_string()))?;
        let slot_id = parse_optional_slot_id(&args)?;
        let targets_focus = slot_id.is_none() || slot_id == self.engine.slots.focus_id();

        if targets_focus {
            let new_component = self.create_mcp_component(view_id)?;
            self.plugin_manager
                .set_active_view(view_id, &mut self.engine)
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
            self.active_view = new_component;
            self.pending_notifications.push(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed"
            }));
        } else if let Some(sid) = slot_id {
            let transformer = self
                .plugin_manager
                .create_transformer(view_id)
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
            self.engine
                .slots
                .set_slot_transformer(sid, transformer)
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        }

        let tool_names: Vec<String> = self
            .active_view
            .tool_schemas()
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        let slot_label = slot_id.or(self.engine.slots.focus_id()).map(|id| id.to_string());
        let data = serde_json::json!({
            "status": "ok",
            "slot_id": slot_label,
            "view_id": view_id,
            "active_view_tools": tool_names,
        });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_open_file(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let path_str = args
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| McpError::InvalidArgs("Missing or empty path parameter".to_string()))?;
        let offset = args.get("offset").and_then(|v| v.as_u64());
        let backing_override = match args.get("backing").and_then(|v| v.as_str()) {
            Some(raw) => Some(
                BackingMode::parse(raw)
                    .ok_or_else(|| McpError::InvalidArgs(format!("Invalid backing mode '{}'", raw)))?,
            ),
            None => None,
        };
        let preload_override = args.get("preload").and_then(|v| v.as_bool());
        let focus = args.get("focus").and_then(|v| v.as_bool()).unwrap_or(true);

        let opened = self
            .engine
            .open_slot_with_options(
                Path::new(path_str),
                offset,
                backing_override,
                preload_override,
                focus,
            )
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        if opened.focused {
            self.sync_active_mcp_view();
        }

        let (opened_path, view_id) = match self.engine.slots.resolve_target(Some(opened.slot_id)) {
            Ok(slot) => {
                let vid = if opened.focused {
                    self.engine.transformer.id().to_string()
                } else {
                    slot.view_id.clone()
                };
                (slot.path.display().to_string(), vid)
            }
            Err(_) => (path_str.to_string(), self.engine.transformer.id().to_string()),
        };
        let status_str = format_engine_status(self.engine.status());
        let data = format_open_file_json(&opened, &opened_path, &view_id, &status_str);
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_file_info(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        self.engine.sync_focus_slot_metadata();
        let status_str = format_engine_status(self.engine.status());
        let workspace_root = self.engine.workspace_root.display().to_string();
        let include_structured = self.supports_structured_content();

        if slot_id.is_none() && self.engine.slots.focus_id().is_none() {
            let data = format_empty_file_info_json(
                &workspace_root,
                self.engine.transformer.id(),
                self.engine.cursor_offset,
                self.engine.retained_capacity,
                &status_str,
            );
            return Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured));
        }

        let is_focus = slot_id.is_none() || slot_id == self.engine.slots.focus_id();
        let slot = self
            .engine
            .slots
            .resolve_target_mut(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let _ = slot.check_freshness();
        let summary = slot.summary(is_focus);
        let data = format_open_file_info_json(
            &summary,
            &workspace_root,
            slot.view.viewport_start_offset(),
            slot.view.viewport_end_offset(),
            slot.view.buffer_capacity(),
            &status_str,
        );
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn store_slot_search_matches(&mut self, resolved_id: SlotId, matches: &[crate::search::GrepMatch]) {
        let active_idx = if matches.is_empty() { None } else { Some(0) };
        if Some(resolved_id) == self.engine.slots.focus_id() {
            self.engine.grep_state.matches = matches.to_vec();
            self.engine.grep_state.active_match_index = active_idx;
            self.engine.is_dirty = true;
        } else if let Ok(slot) = self.engine.slots.resolve_target_mut(Some(resolved_id)) {
            slot.grep_state.matches = matches.to_vec();
            slot.grep_state.active_match_index = active_idx;
        }
    }

    fn tool_search(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs("Missing query parameter".to_string()))?;
        let mode = args
            .get("mode")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs("Missing mode parameter".to_string()))?;
        let effective_query = prepare_search_query(query, mode)?;
        let slot_id = parse_optional_slot_id(&args)?;

        let slot = self
            .engine
            .slots
            .resolve_target(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let resolved_id = slot.id;
        let default_offset = if Some(resolved_id) == self.engine.slots.focus_id() {
            self.engine.cursor_offset
        } else {
            slot.cursor_offset
        };
        let start_offset = args
            .get("start_offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(default_offset);
        let max_matches = args
            .get("max_matches")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).clamp(1, MAX_MCP_SEARCH_MATCHES))
            .unwrap_or(DEFAULT_MCP_SEARCH_MAX_MATCHES);

        let result = self
            .engine
            .search_slot_sync(
                Some(resolved_id),
                effective_query,
                start_offset,
                max_matches.saturating_mul(2),
                DEFAULT_MCP_SEARCH_CHUNK_SIZE,
            )
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let mut filtered: Vec<_> = result
            .matches
            .into_iter()
            .filter(|m| m.start >= start_offset)
            .collect();
        let truncated = result.has_more_forward || filtered.len() > max_matches;
        filtered.truncate(max_matches);
        self.store_slot_search_matches(resolved_id, &filtered);

        let data = format_search_matches_output(
            resolved_id,
            query,
            mode,
            start_offset,
            truncated,
            &filtered,
        );
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_navigate_offset(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| McpError::InvalidArgs("Missing or invalid offset parameter".to_string()))?;
        let slot_id = parse_optional_slot_id(&args)?;
        let cols = args
            .get("cols")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
            .unwrap_or(DEFAULT_MCP_COLS);
        let rows = args
            .get("rows")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
            .unwrap_or(DEFAULT_MCP_ROWS);
        let include_viewport = args
            .get("include_viewport")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let resolved_id = self
            .engine
            .slots
            .resolve_target(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
            .id;
        let (cursor_offset, file_len, clamped) = self
            .engine
            .navigate_slot_offset(Some(resolved_id), offset, cols, rows)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let data = serde_json::json!({
            "status": "ok",
            "slot_id": resolved_id.to_string(),
            "cursor_offset": cursor_offset,
            "file_size": file_len,
            "clamped": clamped,
        });
        let include_structured = self.supports_structured_content();
        let mut result = format_mcp_value_result(data, &mut self.toon_buf, include_structured);
        if include_viewport {
            let vp = self.render_formatted_slot_viewport(Some(resolved_id), Some(cols), Some(rows))?;
            append_indented_toon_section(&mut result, "viewport", &vp);
        }
        Ok(result)
    }

    fn tool_list_slots(&mut self) -> Result<serde_json::Value, McpError> {
        self.engine.sync_focus_slot_metadata();
        let slots_meta = self.engine.slots.list_slots();
        let slots_json: Vec<serde_json::Value> = slots_meta
            .iter()
            .map(format_slot_metadata_json)
            .collect();
        let focus_slot_id = self.engine.slots.focus_id().map(|id| id.to_string());
        let data = serde_json::json!({
            "focus_slot_id": focus_slot_id,
            "slot_count": slots_meta.len(),
            "total_ram_bytes": self.engine.slots.total_ram_bytes(),
            "memory_budget_bytes": self.engine.slots.memory_budget(),
            "slots": slots_json,
        });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_close_slot(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let target_id = parse_optional_slot_id(&args)?
            .or(self.engine.slots.focus_id())
            .ok_or_else(|| {
                McpError::ExecutionFailed("No file currently open in engine session".to_string())
            })?;
        let new_focus = self
            .engine
            .close_slot(target_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        self.sync_active_mcp_view();
        let data = serde_json::json!({
            "status": "ok",
            "closed_slot_id": target_id.to_string(),
            "focus_slot_id": new_focus.map(|id| id.to_string()),
            "open_slots": self.engine.slots.len(),
        });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_pin_region(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| McpError::InvalidArgs("Missing or invalid offset parameter".to_string()))?;
        let len = args
            .get("len")
            .and_then(|v| v.as_u64())
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0)
            .ok_or_else(|| McpError::InvalidArgs("Missing or invalid len parameter (must be >= 1)".to_string()))?;
        let label = args.get("label").and_then(|v| v.as_str()).map(String::from);

        let resolved_id = self
            .engine
            .slots
            .resolve_target(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
            .id;
        let pin = self
            .engine
            .slots
            .pin_region(Some(resolved_id), offset, len, label)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let data = serde_json::json!({
            "status": "ok",
            "slot_id": resolved_id.to_string(),
            "pin_id": pin.id.to_string(),
            "offset": pin.offset,
            "len": pin.len,
            "label": pin.label,
            "stale": pin.stale,
            "total_ram_bytes": self.engine.slots.total_ram_bytes(),
            "memory_budget_bytes": self.engine.slots.memory_budget(),
        });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_unpin_region(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        let pin_id = parse_optional_pin_id(&args)?;
        let resolved_id = self
            .engine
            .slots
            .resolve_target(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
            .id;
        let removed_count = self
            .engine
            .slots
            .unpin_region(Some(resolved_id), pin_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let data = serde_json::json!({
            "status": "ok",
            "slot_id": resolved_id.to_string(),
            "removed_count": removed_count,
            "total_ram_bytes": self.engine.slots.total_ram_bytes(),
        });
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    pub fn handle_tool_call(
        &mut self,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        match tool_name {
            "read_viewport" => self.tool_read_viewport(args),
            "list_available_views" => self.tool_list_available_views(),
            "set_view_mode" => self.tool_set_view_mode(args),
            "navigate_offset" => self.tool_navigate_offset(args),
            "open_file" => self.tool_open_file(args),
            "file_info" => self.tool_file_info(args),
            "search" => self.tool_search(args),
            "list_slots" => self.tool_list_slots(),
            "close_slot" => self.tool_close_slot(args),
            "pin_region" => self.tool_pin_region(args),
            "unpin_region" => self.tool_unpin_region(args),
            _ => self.active_view.invoke_tool(&self.engine, tool_name, args),
        }
    }
}
