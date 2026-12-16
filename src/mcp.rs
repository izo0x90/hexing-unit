use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::backing::BackingMode;
use crate::config::{
    DEFAULT_MCP_COLS, DEFAULT_MCP_PROGRESS_INTERVAL_MS, DEFAULT_MCP_ROWS,
    JSONRPC_ERR_INVALID_PARAMS, JSONRPC_ERR_METHOD_NOT_FOUND, JSONRPC_ERR_PARSE,
    MAX_MCP_BUFFERED_PROGRESS, MAX_MCP_CHANNEL_CAPACITY, MCP_PROTOCOL_VERSION_DEFAULT,
    MCP_PROTOCOL_VERSION_STRUCTURED, MCP_TOON_INSTRUCTIONS, TRANSFORMER_ID_HEX_SYMBOL,
    TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::engine::FileEngine;
use crate::mcp_schemas::{
    append_indented_toon_section, core_host_tool_schemas, format_empty_file_info_json,
    format_mcp_tool_result, format_mcp_value_result, format_open_file_info_json,
    format_open_file_json, format_slot_metadata_json, format_stream_search_output,
    is_core_tool_name, parse_optional_bool, parse_optional_pin_id, parse_optional_str,
    parse_optional_u64, parse_optional_viewport_dims, parse_plugin_tool_schemas,
    parse_search_tool_args, ParsedSearchToolArgs,
};
use crate::mcp_transport::{
    is_valid_rpc_token, spawn_stdio_reader, CancelScopeGuard, StdinFrame,
};
use crate::plugin::{NativePlugin, PluginManager};
use crate::search_stream::StreamSearchResult;
use crate::slots::SlotId;

pub use crate::mcp_schemas::parse_optional_slot_id;
pub use crate::mcp_transport::ActiveCancelTracker;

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
    cancel_tracker: Arc<ActiveCancelTracker>,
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
            cancel_tracker: Arc::new(ActiveCancelTracker::default()),
        }
    }

    pub fn cancel_tracker(&self) -> Arc<ActiveCancelTracker> {
        Arc::clone(&self.cancel_tracker)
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
        self.process_raw_line_live(line, None)
    }

    fn parse_error_response(message: String) -> serde_json::Value {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": serde_json::Value::Null,
            "error": {
                "code": JSONRPC_ERR_PARSE,
                "message": message
            }
        })
    }

    fn process_raw_line_live(
        &mut self,
        line: &str,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Vec<serde_json::Value> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(req) => self.process_request_live(req, live_emit),
            Err(err) => vec![Self::parse_error_response(format!("Parse error: {}", err))],
        }
    }

    pub fn process_request(&mut self, req: serde_json::Value) -> Vec<serde_json::Value> {
        self.process_request_live(req, None)
    }

    fn process_request_live(
        &mut self,
        req: serde_json::Value,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Vec<serde_json::Value> {
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| serde_json::json!({}));
        let Some(id) = req.get("id").cloned() else {
            if method == "notifications/cancelled" {
                if let Some(req_id) = params.get("requestId") {
                    self.cancel_tracker.cancel(req_id);
                }
            }
            return Vec::new();
        };

        let primary = match method {
            "initialize" => self.handle_initialize(id, &params),
            "ping" => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": self.tool_schemas() }
            }),
            "tools/call" => self.handle_jsonrpc_tool_call(id, &params, live_emit),
            _ => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": JSONRPC_ERR_METHOD_NOT_FOUND,
                    "message": format!("Method not found: {}", method)
                }
            }),
        };

        let mut out = Vec::with_capacity(self.pending_notifications.len() + 1);
        let mut post_notifications = Vec::new();
        for notif in self.pending_notifications.drain(..) {
            if notif.get("method").and_then(|v| v.as_str()) == Some("notifications/progress") {
                out.push(notif);
            } else {
                post_notifications.push(notif);
            }
        }
        if self.pending_notifications.capacity() > MAX_MCP_BUFFERED_PROGRESS {
            self.pending_notifications.shrink_to_fit();
        }
        out.push(primary);
        out.extend(post_notifications);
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
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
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
        let progress_token = params
            .get("_meta")
            .and_then(|m| m.get("progressToken"))
            .filter(|v| is_valid_rpc_token(v))
            .cloned();
        let cancel_token = self.cancel_tracker.begin(id.clone());
        let _guard = CancelScopeGuard {
            tracker: Arc::clone(&self.cancel_tracker),
        };

        match self.handle_tool_call_with_context(
            tool_name,
            arguments,
            Some(cancel_token),
            progress_token,
            live_emit,
        ) {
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

    fn dispatch_stdio_line<W: Write>(&mut self, line: &str, writer: &mut W) -> std::io::Result<()> {
        let mut write_err: Option<std::io::Error> = None;
        let emit_tracker = Arc::clone(&self.cancel_tracker);
        let responses = self.process_raw_line_live(
            line,
            Some(&mut |notif| {
                if write_err.is_none() {
                    if let Err(err) = writeln!(writer, "{}", notif).and_then(|_| writer.flush()) {
                        write_err = Some(err);
                        emit_tracker.cancel_active();
                    }
                }
            }),
        );
        if let Some(err) = write_err {
            return Err(err);
        }
        for message in responses {
            writeln!(writer, "{}", message)?;
        }
        writer.flush()
    }

    pub fn run_stdio<R: BufRead + Send + 'static, W: Write>(
        &mut self,
        reader: R,
        mut writer: W,
    ) -> std::io::Result<()> {
        let tracker = Arc::clone(&self.cancel_tracker);
        let (tx, rx) = std::sync::mpsc::sync_channel::<StdinFrame>(MAX_MCP_CHANNEL_CAPACITY);
        let reader_handle = spawn_stdio_reader(reader, tracker, tx);

        while let Ok(frame) = rx.recv() {
            let step = match frame {
                StdinFrame::IoError(err) => Err(err),
                StdinFrame::ParseError(msg) => {
                    let resp = Self::parse_error_response(msg);
                    writeln!(writer, "{}", resp).and_then(|_| writer.flush())
                }
                StdinFrame::Line(line) => self.dispatch_stdio_line(&line, &mut writer),
            };
            if let Err(err) = step {
                drop(rx);
                return Err(err);
            }
        }
        let _ = reader_handle.join();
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
        let status_str = self.engine.status().to_string();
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
        let (cols, rows) = parse_optional_viewport_dims(&args)?;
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
        let offset = parse_optional_u64(&args, "offset")?;
        let backing_override = match parse_optional_str(&args, "backing")? {
            Some(raw) => Some(
                BackingMode::parse(raw)
                    .ok_or_else(|| McpError::InvalidArgs(format!("Invalid backing mode '{}'", raw)))?,
            ),
            None => None,
        };
        let preload_override = parse_optional_bool(&args, "preload")?;
        let focus = parse_optional_bool(&args, "focus")?.unwrap_or(true);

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
        let status_str = self.engine.status().to_string();
        let data = format_open_file_json(&opened, &opened_path, &view_id, &status_str);
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(data, &mut self.toon_buf, include_structured))
    }

    fn tool_file_info(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        self.engine.sync_focus_slot_metadata();
        let status_str = self.engine.status().to_string();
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

    fn run_slot_search_with_progress(
        &mut self,
        resolved_id: SlotId,
        parsed: &ParsedSearchToolArgs,
        start_offset: u64,
        token: &Arc<AtomicBool>,
        ptok: &serde_json::Value,
        mut live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<(StreamSearchResult, Vec<serde_json::Value>), McpError> {
        let mut buffered_progress: Vec<serde_json::Value> = Vec::new();
        let min_interval = Duration::from_millis(DEFAULT_MCP_PROGRESS_INTERVAL_MS);
        let mut last_emit: Option<Instant> = None;
        let mut last_progress: u64 = 0;

        let mut progress_cb = |progress: u64, total: u64| {
            let now = Instant::now();
            let is_first = last_emit.is_none();
            let is_final = progress >= total && progress > last_progress;
            let interval_ok = last_emit.is_some_and(|t| now.duration_since(t) >= min_interval);
            if !(is_first || is_final || interval_ok) {
                return;
            }
            last_emit = Some(now);
            last_progress = progress;
            let notif = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": { "progressToken": ptok, "progress": progress, "total": total }
            });
            if let Some(emit) = live_emit.as_deref_mut() {
                emit(notif);
            } else if buffered_progress.len() < MAX_MCP_BUFFERED_PROGRESS {
                buffered_progress.push(notif);
            } else if is_final {
                if let Some(last) = buffered_progress.last_mut() {
                    *last = notif;
                }
            }
        };
        let result = self
            .engine
            .stream_search_slot(
                Some(resolved_id),
                &parsed.query,
                parsed.query_mode,
                start_offset,
                parsed.direction,
                parsed.budget,
                token,
                Some(&mut progress_cb),
            )
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        Ok((result, buffered_progress))
    }

    fn tool_search(
        &mut self,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_search_tool_args(&args)?;
        let slot = self
            .engine
            .slots
            .resolve_target(parsed.slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let resolved_id = slot.id;
        let default_offset = if Some(resolved_id) == self.engine.slots.focus_id() {
            self.engine.cursor_offset
        } else {
            slot.cursor_offset
        };
        let start_offset = parsed.start_offset.unwrap_or(default_offset);
        let token = cancel_token.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

        let result = if let Some(ref ptok) = progress_token {
            let (res, buffered) = self.run_slot_search_with_progress(
                resolved_id,
                &parsed,
                start_offset,
                &token,
                ptok,
                live_emit,
            )?;
            self.pending_notifications.extend(buffered);
            res
        } else {
            self.engine
                .stream_search_slot(
                    Some(resolved_id),
                    &parsed.query,
                    parsed.query_mode,
                    start_offset,
                    parsed.direction,
                    parsed.budget,
                    &token,
                    None,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
        };

        let data = format_stream_search_output(resolved_id, &parsed.query, &parsed.mode, &result);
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
        let (cols_opt, rows_opt) = parse_optional_viewport_dims(&args)?;
        let cols = cols_opt.unwrap_or(DEFAULT_MCP_COLS);
        let rows = rows_opt.unwrap_or(DEFAULT_MCP_ROWS);
        let include_viewport = parse_optional_bool(&args, "include_viewport")?.unwrap_or(false);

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
            .ok_or_else(|| {
                McpError::InvalidArgs("Missing or invalid len parameter (must be >= 1)".to_string())
            })?;
        let label = parse_optional_str(&args, "label")?.map(String::from);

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
        self.handle_tool_call_with_context(tool_name, args, None, None, None)
    }

    fn handle_tool_call_with_context(
        &mut self,
        tool_name: &str,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        match tool_name {
            "read_viewport" => self.tool_read_viewport(args),
            "list_available_views" => self.tool_list_available_views(),
            "set_view_mode" => self.tool_set_view_mode(args),
            "navigate_offset" => self.tool_navigate_offset(args),
            "open_file" => self.tool_open_file(args),
            "file_info" => self.tool_file_info(args),
            "search" => self.tool_search(args, cancel_token, progress_token, live_emit),
            "list_slots" => self.tool_list_slots(),
            "close_slot" => self.tool_close_slot(args),
            "pin_region" => self.tool_pin_region(args),
            "unpin_region" => self.tool_unpin_region(args),
            _ => {
                let is_plugin_tool = self
                    .active_view
                    .tool_schemas()
                    .iter()
                    .any(|s| s.get("name").and_then(|v| v.as_str()) == Some(tool_name));
                if is_plugin_tool {
                    let slot_id = parse_optional_slot_id(&args)?;
                    self.engine
                        .prepare_slot_for_plugin_read(slot_id, DEFAULT_MCP_COLS, DEFAULT_MCP_ROWS)
                        .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
                }
                self.active_view.invoke_tool(&self.engine, tool_name, args)
            }
        }
    }
}
