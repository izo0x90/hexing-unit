use crate::engine::FileEngine;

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
    fn view_id(&self) -> &'static str;

    /// Generates the TOON table representation of the viewport state for LLM agent context windows.
    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str;

    /// Exposes JSON Schemas for view-specific MCP tools.
    fn tool_schemas(&self) -> Vec<serde_json::Value>;

    /// Executes a view-specific MCP tool call requested by an AI client.
    fn invoke_tool(&mut self, tool_name: &str, args: serde_json::Value) -> Result<serde_json::Value, McpError>;
}

pub struct HexMcpComponent;

impl McpViewComponent for HexMcpComponent {
    fn view_id(&self) -> &'static str {
        "core.hex_symbol"
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    fn invoke_tool(&mut self, tool_name: &str, _args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        Err(McpError::UnknownTool(tool_name.to_string()))
    }
}

pub struct PlainTextMcpComponent;

impl McpViewComponent for PlainTextMcpComponent {
    fn view_id(&self) -> &'static str {
        "core.plain_text"
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    fn invoke_tool(&mut self, tool_name: &str, _args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        Err(McpError::UnknownTool(tool_name.to_string()))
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
    let cols = cols.unwrap_or(crate::config::DEFAULT_MCP_COLS);
    let rows = rows.unwrap_or(crate::config::DEFAULT_MCP_ROWS);
    engine.transform_active_view(cols, rows);
    Some(engine.active_agent_representation())
}

pub fn mcp_agent_stream_request(engine: &mut FileEngine) -> Option<&str> {
    mcp_agent_stream_request_with_bounds(engine, None, None)
}

/// Universal MCP Server hosting core JSON-RPC tools (`read_viewport`, `list_available_views`,
/// `set_view_mode`, `navigate_offset`) operating FileEngine in process isolation from TUI.
pub struct McpServer {
    pub engine: FileEngine,
    pub plugin_manager: crate::plugin::PluginManager,
}

impl McpServer {
    pub fn new(engine: FileEngine, plugin_manager: crate::plugin::PluginManager) -> Self {
        Self {
            engine,
            plugin_manager,
        }
    }

    pub fn tool_schemas() -> Vec<serde_json::Value> {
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

    fn tool_read_viewport(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        if self.engine.file_view.is_none() {
            return Err(McpError::ExecutionFailed("No file currently open in engine session".to_string()));
        }
        let cols = args.get("cols").and_then(|v| v.as_u64()).map(|v| v as usize);
        let rows = args.get("rows").and_then(|v| v.as_u64()).map(|v| v as usize);
        let status_str = match self.engine.status() {
            crate::engine::EngineStatus::Ready => "Ready".to_string(),
            crate::engine::EngineStatus::Loading { target_offset } => {
                format!("Loading (offset {})", target_offset)
            }
            crate::engine::EngineStatus::Searching { query } => {
                format!("Searching ({})", query)
            }
            crate::engine::EngineStatus::ErrorBanner(err) => {
                format!("Error: {}", err)
            }
        };
        let view_id = self.engine.transformer.id();
        let toon_body = mcp_agent_stream_request_with_bounds(&mut self.engine, cols, rows).unwrap_or("");
        let formatted = format!("# STATUS: {}\n# VIEW: {}\n{}", status_str, view_id, toon_body);
        Ok(serde_json::json!({ "content": [{ "type": "text", "text": formatted }] }))
    }

    fn tool_list_available_views(&self) -> Result<serde_json::Value, McpError> {
        let views: Vec<serde_json::Value> = self
            .plugin_manager
            .available_views()
            .into_iter()
            .map(|desc| {
                serde_json::json!({
                    "id": desc.id,
                    "name": desc.name,
                    "description": desc.description,
                })
            })
            .collect();
        Ok(serde_json::json!({ "views": views }))
    }

    fn tool_set_view_mode(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let view_id = args.get("view_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArgs("Missing view_id parameter".to_string()))?;
        self.plugin_manager
            .set_active_view(view_id, &mut self.engine)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        Ok(serde_json::json!({ "status": "ok", "view_id": view_id }))
    }

    fn tool_navigate_offset(&mut self, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        let offset = args.get("offset")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| McpError::InvalidArgs("Missing or invalid offset parameter".to_string()))?;
        let file_len = self.engine.file_view.as_ref().and_then(|v| v.file_size().ok()).unwrap_or(0);
        let clamped_offset = if file_len > 0 {
            offset.min(file_len.saturating_sub(1))
        } else {
            offset
        };
        let cols = args.get("cols").and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(crate::config::DEFAULT_MCP_COLS);
        let rows = args.get("rows").and_then(|v| v.as_u64()).map(|v| v as usize).unwrap_or(crate::config::DEFAULT_MCP_ROWS);
        let _ = self.engine.handle_signal(
            crate::engine::EngineSignal::JumpToOffset(clamped_offset),
            cols,
            rows,
        );
        Ok(serde_json::json!({ "status": "ok", "cursor_offset": self.engine.cursor_offset }))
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
            _ => Err(McpError::UnknownTool(tool_name.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;


use crate::engine::FileEngine;
    use std::io::Write;

    fn create_temp_test_file(name: &str, content: &[u8]) -> std::path::PathBuf {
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

        let expected_cols = crate::config::DEFAULT_MCP_COLS;

        // Test (c): issuing request without prior human render transforms and returns a well-formed table
        let toon = mcp_agent_stream_request(&mut engine).unwrap().to_string();

        assert_eq!(
            engine.file_view.as_ref().unwrap().view_size(),
            expected_cols * crate::config::DEFAULT_MCP_ROWS
        );

        // Test (a): first line is the viewport header, second line is pane-title header
        assert!(toon.starts_with("# VIEWPORT: "));

        let line_count_val = engine.transformer.line_count();
        let toon_lines: Vec<&str> = toon.lines().collect();
        assert_eq!(toon_lines.len(), line_count_val + 2);
        assert_eq!(toon_lines[1], "address\thex\tsymbol");

        // Test (b): reciprocity
        for r in 0..line_count_val {
            let addr_slice = engine.active_pane_line(0, r).unwrap();
            let hex_slice = engine.active_pane_line(1, r).unwrap();
            let sym_slice = engine.active_pane_line(2, r).unwrap();
            let joined = format!("{}\t{}\t{}", addr_slice, hex_slice, sym_slice);
            assert_eq!(toon_lines[r + 2], joined);
        }

        // Test (d): clean viewport request performs zero additional transform() allocations (same content)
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
    fn test_universal_mcp_host_tools_schemas_and_execution() {
        let content = b"universal mcp host tools test buffer data";
        let path = create_temp_test_file("hexing_test_mcp_host_tools.txt", content);

        let mut engine = FileEngine::new(std::env::temp_dir(), 1000);
        engine.open_file(&path).unwrap();
        let plugin_mgr = crate::plugin::PluginManager::new();

        let mut server = McpServer::new(engine, plugin_mgr);

        // 1. Verify schemas
        let schemas = McpServer::tool_schemas();
        let names: Vec<&str> = schemas.iter().filter_map(|s| s.get("name").and_then(|n| n.as_str())).collect();
        assert!(names.contains(&"read_viewport"));
        assert!(names.contains(&"list_available_views"));
        assert!(names.contains(&"set_view_mode"));
        assert!(names.contains(&"navigate_offset"));

        // 2. Test read_viewport
        let res = server.handle_tool_call("read_viewport", serde_json::json!({})).unwrap();
        let text = res["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# STATUS: Ready"));
        assert!(text.contains("# VIEW: core.hex_symbol"));
        assert!(text.contains("# VIEWPORT: "));

        // 3. Test list_available_views
        let res_views = server.handle_tool_call("list_available_views", serde_json::json!({})).unwrap();
        let views_array = res_views["views"].as_array().unwrap();
        assert!(views_array.iter().any(|v| v["id"] == "core.hex_symbol"));
        assert!(views_array.iter().any(|v| v["id"] == "core.plain_text"));

        // 4. Test set_view_mode
        let res_set = server.handle_tool_call("set_view_mode", serde_json::json!({ "view_id": "core.plain_text" })).unwrap();
        assert_eq!(res_set["status"], "ok");
        assert_eq!(res_set["view_id"], "core.plain_text");
        assert_eq!(server.engine.transformer.id(), "core.plain_text");

        // 5. Test navigate_offset with saturating u64 arithmetic
        let res_nav = server.handle_tool_call("navigate_offset", serde_json::json!({ "offset": 15 })).unwrap();
        assert_eq!(res_nav["status"], "ok");
        assert_eq!(res_nav["cursor_offset"], 15);
        assert_eq!(server.engine.cursor_offset, 15);

        // Clamping to file size
        let res_nav_large = server.handle_tool_call("navigate_offset", serde_json::json!({ "offset": 99999 })).unwrap();
        assert_eq!(res_nav_large["status"], "ok");
        assert_eq!(res_nav_large["cursor_offset"], (content.len() - 1) as u64);

        let _ = std::fs::remove_file(path);
    }
}
