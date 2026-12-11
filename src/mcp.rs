use std::io::{BufRead, Write};
use std::sync::Arc;

use crate::config::{
    DEFAULT_MCP_COLS, DEFAULT_MCP_ROWS, JSONRPC_ERR_INVALID_PARAMS, JSONRPC_ERR_METHOD_NOT_FOUND,
    JSONRPC_ERR_PARSE, MCP_PROTOCOL_VERSION_DEFAULT, MCP_PROTOCOL_VERSION_STRUCTURED,
    TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::engine::{EngineSignal, EngineStatus, FileEngine};
use crate::plugin::{NativePlugin, PluginManager};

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
}

impl PluginMcpView {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        Self { plugin }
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
        let bytes = engine
            .file_view
            .as_ref()
            .map(|fv| fv.active_bytes())
            .unwrap_or(&[]);

        let output = self
            .plugin
            .invoke_tool_with_bytes(bytes, engine.cursor_offset, matched_raw, &args_json)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let structured = serde_json::from_str::<serde_json::Value>(&output)
            .ok()
            .filter(|v| v.is_object());
        Ok(format_mcp_tool_result(output, structured, true))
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

fn is_core_tool_name(name: &str) -> bool {
    matches!(
        name,
        "read_viewport"
            | "list_available_views"
            | "set_view_mode"
            | "navigate_offset"
            | "open_file"
            | "file_info"
            | "search"
    )
}

fn core_host_tool_schemas() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": "read_viewport",
            "description": "Reads the formatted viewport table of the active file around the current cursor position. The column structure and formatting automatically adapt to the active view mode.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cols": { "type": "integer", "minimum": 1, "description": "Optional column/width override for this read" },
                    "rows": { "type": "integer", "minimum": 1, "description": "Optional row/height override for this read" }
                },
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "list_available_views",
            "description": "Lists all registered built-in and dynamic C-ABI plugin views, returning their unique view_id strings, human-readable names, and format descriptions.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "set_view_mode",
            "description": "Switches the active view mode using a view_id from list_available_views. Dynamically transforms how underlying file bytes are structured and displayed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "view_id": { "type": "string", "description": "Target view mode identifier (e.g. 'core.hex_symbol', 'core.plain_text', or a C-ABI plugin view_id)" }
                },
                "required": ["view_id"],
                "additionalProperties": false
            }
        }),
        serde_json::json!({
            "name": "navigate_offset",
            "description": "Moves the file cursor to a target byte offset. Updates the session viewport position so subsequent calls inspect data at the new location.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": "integer", "minimum": 0, "description": "Absolute byte offset in the file" },
                    "cols": { "type": "integer", "minimum": 1, "description": "Optional column/width override for this read" },
                    "rows": { "type": "integer", "minimum": 1, "description": "Optional row/height override for this read" }
                },
                "required": ["offset"],
                "additionalProperties": false
            }
        }),
    ]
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
    engine.file_view.as_ref()?;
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
            pending_notifications: Vec::new(),
        }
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
        self.protocol_version.as_str() >= MCP_PROTOCOL_VERSION_STRUCTURED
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
                }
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

    fn tool_read_viewport(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        if self.engine.file_view.is_none() {
            return Err(McpError::ExecutionFailed(
                "No file currently open in engine session".to_string(),
            ));
        }
        let cols = args.get("cols").and_then(|v| v.as_u64()).map(|v| v as usize);
        let rows = args.get("rows").and_then(|v| v.as_u64()).map(|v| v as usize);
        let status_str = format_engine_status(self.engine.status());
        let view_id = self.engine.transformer.id().to_string();
        let toon_body =
            mcp_agent_stream_request_with_bounds(&mut self.engine, cols, rows).unwrap_or("");
        let formatted = format!("# STATUS: {}\n# VIEW: {}\n{}", status_str, view_id, toon_body);
        Ok(format_mcp_tool_result(formatted, None, false))
    }

    fn tool_list_available_views(&self) -> Result<serde_json::Value, McpError> {
        let descriptors = self.plugin_manager.available_views();
        let mut lines = Vec::with_capacity(descriptors.len() + 1);
        lines.push("id\tname\tdescription".to_string());
        let mut views_json = Vec::with_capacity(descriptors.len());
        for desc in descriptors {
            lines.push(format!("{}\t{}\t{}", desc.id, desc.name, desc.description));
            views_json.push(serde_json::json!({
                "id": desc.id,
                "name": desc.name,
                "description": desc.description,
            }));
        }
        let structured = serde_json::json!({ "views": views_json });
        Ok(format_mcp_tool_result(
            lines.join("\n"),
            Some(structured),
            self.supports_structured_content(),
        ))
    }

    fn tool_set_view_mode(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let view_id = args
            .get("view_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs("Missing view_id parameter".to_string()))?;

        let new_component = self.create_mcp_component(view_id)?;
        self.plugin_manager
            .set_active_view(view_id, &mut self.engine)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        self.active_view = new_component;

        self.pending_notifications.push(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }));

        let view_tools = self.active_view.tool_schemas();
        let tool_names: Vec<String> = view_tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        let mut text = format!("Switched active view to '{}'.", view_id);
        if !view_tools.is_empty() {
            text.push_str("\nActive view tools:");
            for tool in &view_tools {
                let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let desc = tool
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                text.push_str(&format!("\n- {}: {}", name, desc));
            }
        }
        let structured = serde_json::json!({
            "status": "ok",
            "view_id": view_id,
            "active_view_tools": tool_names,
        });
        Ok(format_mcp_tool_result(
            text,
            Some(structured),
            self.supports_structured_content(),
        ))
    }

    fn tool_navigate_offset(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| McpError::InvalidArgs("Missing or invalid offset parameter".to_string()))?;
        let file_len = self
            .engine
            .file_view
            .as_ref()
            .and_then(|v| v.file_size().ok())
            .unwrap_or(0);
        let clamped_offset = if file_len > 0 {
            offset.min(file_len.saturating_sub(1))
        } else {
            offset
        };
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
        self.engine
            .handle_signal(EngineSignal::JumpToOffset(clamped_offset), cols, rows)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let text = format!("Moved cursor to byte offset {}.", self.engine.cursor_offset);
        let structured = serde_json::json!({
            "status": "ok",
            "cursor_offset": self.engine.cursor_offset,
        });
        Ok(format_mcp_tool_result(
            text,
            Some(structured),
            self.supports_structured_content(),
        ))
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
            _ => self.active_view.invoke_tool(&self.engine, tool_name, args),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{
        FFIMatchRange, FFIPluginManifest, FFIPluginVTable, FFISlice, FFIStatus, HEXING_ABI_VERSION,
    };
    use crate::engine::FileEngine;
    use crate::plugin::PluginDescriptor;
    use std::ffi::c_void;
    use std::path::PathBuf;

    fn create_temp_test_file(name: &str, content: &[u8]) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(content).unwrap();
        path
    }

    #[test]
    fn test_mcp_agent_stream_request_behavior() {
        let content = b"hello world from mcp agent!";
        let path = create_temp_test_file("hexing_test_mcp.txt", content);

        let mut engine = FileEngine::new(std::env::temp_dir(), 1000);
        engine.open_file(&path).unwrap();

        let expected_cols = DEFAULT_MCP_COLS;
        let toon = mcp_agent_stream_request(&mut engine).unwrap().to_string();

        assert_eq!(
            engine.file_view.as_ref().unwrap().view_size(),
            expected_cols * DEFAULT_MCP_ROWS
        );
        assert!(toon.starts_with("# VIEWPORT: "));

        let line_count_val = engine.transformer.line_count();
        let toon_lines: Vec<&str> = toon.lines().collect();
        assert_eq!(toon_lines.len(), line_count_val + 2);
        assert_eq!(toon_lines[1], "address\thex\tsymbol");

        for r in 0..line_count_val {
            let addr_slice = engine.active_pane_line(0, r).unwrap();
            let hex_slice = engine.active_pane_line(1, r).unwrap();
            let sym_slice = engine.active_pane_line(2, r).unwrap();
            let joined = format!("{}\t{}\t{}", addr_slice, hex_slice, sym_slice);
            assert_eq!(toon_lines[r + 2], joined);
        }

        engine.is_dirty = false;
        let repr2 = mcp_agent_stream_request(&mut engine).unwrap().to_string();
        assert_eq!(toon, repr2);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_mcp_component_trait_objects() {
        let hex_mcp: Box<dyn McpViewComponent> = Box::new(HexMcpComponent);
        assert_eq!(hex_mcp.view_id(), "core.hex_symbol");
        assert!(hex_mcp.tool_schemas().is_empty());

        let plain_mcp: Box<dyn McpViewComponent> = Box::new(PlainTextMcpComponent);
        assert_eq!(plain_mcp.view_id(), "core.plain_text");
        assert!(plain_mcp.tool_schemas().is_empty());
    }

    #[test]
    fn test_plugin_mcp_view_pure_visualizer() {
        unsafe extern "C" fn ok_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_create(_: *mut *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_destroy(_: *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus { unsafe { *out = t; }; FFIStatus::OK }
        unsafe extern "C" fn ok_align(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus { unsafe { *out = o; }; FFIStatus::OK }
        unsafe extern "C" fn ok_coords(_: *const c_void, _: u64, _: u64, _: u64, r: *mut u64, c: *mut u64) -> FFIStatus { unsafe { *r = 0; *c = 0; }; FFIStatus::OK }
        unsafe extern "C" fn ok_transform(_: *mut c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_lines(_: *const c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn ok_pane(_: *const c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_agent(_: *const c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_tool(_: *mut c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_free(_: *mut FFISlice) {}

        let vtable = FFIPluginVTable {
            abi_version: HEXING_ABI_VERSION,
            _padding0: 0,
            manifest: ok_manifest,
            create: ok_create,
            destroy: ok_destroy,
            calculate_cols: ok_cols,
            align_to_row_start: ok_align,
            offset_to_local_coords: ok_coords,
            transform: ok_transform,
            line_count: ok_lines,
            get_pane_line: ok_pane,
            get_agent_representation: ok_agent,
            invoke_tool: ok_tool,
            free_slice: ok_free,
        };
        let desc = PluginDescriptor {
            id: "mcp.pure_visualizer".to_string(),
            name: "Pure Viz".to_string(),
            description: "Test MCP view".to_string(),
            file_path: PathBuf::from("test.so"),
            mcp_tool_json_schema: "{}".to_string(),
            panes: Vec::new(),
            is_builtin: false,
        };
        let mut dummy_inst: u32 = 1;
        let plugin = Arc::new(NativePlugin::new_in_process(
            desc,
            vtable,
            &mut dummy_inst as *mut u32 as *mut c_void,
        ));
        let engine = FileEngine::new(std::env::temp_dir(), 1000);
        let mut mcp_view = PluginMcpView::new(plugin);

        assert_eq!(mcp_view.view_id(), "mcp.pure_visualizer");
        assert!(mcp_view.tool_schemas().is_empty());
        assert!(mcp_view.invoke_tool(&engine, "dummy_tool", serde_json::Value::Null).is_err());
    }

    #[test]
    fn test_universal_mcp_host_tools_schemas_and_execution() {
        let content = b"universal mcp host tools test buffer data";
        let path = create_temp_test_file("hexing_test_mcp_host_tools.txt", content);

        let mut engine = FileEngine::new(std::env::temp_dir(), 1000);
        engine.open_file(&path).unwrap();
        let plugin_mgr = PluginManager::new();

        let mut server = McpServer::new(engine, plugin_mgr);
        server.protocol_version = MCP_PROTOCOL_VERSION_STRUCTURED.to_string();

        let schemas = server.tool_schemas();
        let names: Vec<&str> = schemas.iter().filter_map(|s| s.get("name").and_then(|n| n.as_str())).collect();
        assert!(names.contains(&"read_viewport"));
        assert!(names.contains(&"list_available_views"));
        assert!(names.contains(&"set_view_mode"));
        assert!(names.contains(&"navigate_offset"));

        let res = server.handle_tool_call("read_viewport", serde_json::json!({})).unwrap();
        let text = res["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# STATUS: Ready"));
        assert!(text.contains("# VIEW: core.hex_symbol"));
        assert!(text.contains("# VIEWPORT: "));
        assert!(res.get("structuredContent").is_none());

        let res_views = server.handle_tool_call("list_available_views", serde_json::json!({})).unwrap();
        assert!(res_views["content"][0]["text"].as_str().unwrap().contains("core.hex_symbol"));
        let views_array = res_views["structuredContent"]["views"].as_array().unwrap();
        assert!(views_array.iter().any(|v| v["id"] == "core.hex_symbol"));
        assert!(views_array.iter().any(|v| v["id"] == "core.plain_text"));

        let res_set = server.handle_tool_call("set_view_mode", serde_json::json!({ "view_id": "core.plain_text" })).unwrap();
        assert_eq!(res_set["structuredContent"]["status"], "ok");
        assert_eq!(res_set["structuredContent"]["view_id"], "core.plain_text");
        assert_eq!(server.engine.transformer.id(), "core.plain_text");
        assert_eq!(server.active_view.view_id(), "core.plain_text");

        let res_nav = server.handle_tool_call("navigate_offset", serde_json::json!({ "offset": 15 })).unwrap();
        assert_eq!(res_nav["structuredContent"]["status"], "ok");
        assert_eq!(res_nav["structuredContent"]["cursor_offset"], 15);
        assert_eq!(server.engine.cursor_offset, 15);

        let res_nav_large = server.handle_tool_call("navigate_offset", serde_json::json!({ "offset": 99999 })).unwrap();
        assert_eq!(res_nav_large["structuredContent"]["cursor_offset"], (content.len() - 1) as u64);

        let _ = std::fs::remove_file(path);
    }
}
