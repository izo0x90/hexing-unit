use std::ffi::c_void;
use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hexing_unit::abi::{
    FFIByteSource, FFIMatchRange, FFIPluginManifest, FFIPluginVTable, FFISlice, FFIStatus, HEXING_ABI_VERSION,
};
use hexing_unit::config::{
    DEFAULT_MCP_COLS, DEFAULT_MCP_ROWS, JSONRPC_ERR_INVALID_PARAMS, JSONRPC_ERR_METHOD_NOT_FOUND,
    JSONRPC_ERR_PARSE, MAX_MCP_SEARCH_MATCHES, MCP_PROTOCOL_VERSION_DEFAULT,
    MCP_PROTOCOL_VERSION_STRUCTURED,
};
use hexing_unit::engine::FileEngine;
use hexing_unit::mcp::{
    HexMcpComponent, McpServer, McpViewComponent, PlainTextMcpComponent, PluginMcpView,
    mcp_agent_stream_request, sanitize_plugin_id,
};
use hexing_unit::plugin::{NativePlugin, PluginDescriptor, PluginManager};

fn create_temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn create_temp_test_file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    file.write_all(content).unwrap();
    path
}

fn run_jsonrpc_lines(server: &mut McpServer, requests: &[&str]) -> Vec<serde_json::Value> {
    let input = format!("{}\n", requests.join("\n"));
    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let mut output = Vec::new();
    server.run_stdio(reader, &mut output).unwrap();
    let out_str = String::from_utf8(output).unwrap();
    out_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .collect()
}

fn make_mock_plugin_vtable() -> FFIPluginVTable {
    unsafe extern "C" fn ok_manifest(_: *mut FFIPluginManifest) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_create(_: *mut *mut c_void) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_destroy(_: *mut c_void) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus {
        unsafe {
            *out = t;
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_align(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus {
        unsafe {
            *out = o;
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_coords(
        _: *const c_void,
        _: u64,
        _: u64,
        _: u64,
        r: *mut u64,
        c: *mut u64,
    ) -> FFIStatus {
        unsafe {
            *r = 0;
            *c = 0;
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_transform(
        _: *mut c_void,
        _: *const u8,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: *const FFIMatchRange,
        _: u64,
        _: i64,
        _: *const FFIByteSource,
    ) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_lines(_: *const c_void, out: *mut u64) -> FFIStatus {
        unsafe {
            *out = 0;
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_pane(_: *const c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_agent(_: *const c_void, _: *mut FFISlice) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_tool(
        _: *mut c_void,
        _: *const u8,
        _: u64,
        _: u64,
        _: FFISlice,
        _: FFISlice,
        _: *mut FFISlice,
        _: *const FFIByteSource,
    ) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn ok_free(_: *mut FFISlice) {}

    FFIPluginVTable {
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
    }
}

#[test]
fn test_mcp_agent_stream_request_behavior() {
    let dir = create_temp_dir("hexing_mcp_stream_behavior");
    let content = b"hello world from mcp agent!";
    let path = create_temp_test_file(&dir, "hexing_test_mcp.txt", content);

    let mut engine = FileEngine::new(dir.clone(), 1000);
    engine.open_file(&path).unwrap();

    let expected_cols = DEFAULT_MCP_COLS;
    let toon = mcp_agent_stream_request(&mut engine).unwrap().to_string();

    assert_eq!(
        engine.active_view().unwrap().view_size(),
        expected_cols * DEFAULT_MCP_ROWS
    );
    assert!(toon.starts_with("start_offset: "));

    let line_count_val = engine.transformer.line_count();
    let decoded: serde_json::Value =
        toon_format::decode_default(&toon).expect("MCP viewport must decode as valid TOON v4.4");
    let toon_rows = decoded["rows"].as_array().unwrap();
    assert_eq!(toon_rows.len(), line_count_val);

    for (r, row) in toon_rows.iter().enumerate().take(line_count_val) {
        let addr_slice = engine.active_pane_line(0, r).unwrap();
        let hex_slice = engine.active_pane_line(1, r).unwrap();
        let sym_slice = engine.active_pane_line(2, r).unwrap();
        assert_eq!(row["address"].as_str().unwrap(), addr_slice);
        assert_eq!(row["hex"].as_str().unwrap(), hex_slice);
        assert_eq!(row["symbol"].as_str().unwrap(), sym_slice);
    }

    engine.is_dirty = false;
    let repr2 = mcp_agent_stream_request(&mut engine).unwrap().to_string();
    assert_eq!(toon, repr2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_component_trait_objects_and_pure_visualizer() {
    let hex_mcp: Box<dyn McpViewComponent> = Box::new(HexMcpComponent);
    assert_eq!(hex_mcp.view_id(), "core.hex_symbol");
    assert!(hex_mcp.tool_schemas().is_empty());

    let plain_mcp: Box<dyn McpViewComponent> = Box::new(PlainTextMcpComponent);
    assert_eq!(plain_mcp.view_id(), "core.plain_text");
    assert!(plain_mcp.tool_schemas().is_empty());

    let vtable = make_mock_plugin_vtable();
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
    assert_eq!(sanitize_plugin_id("com.acme.elf-v1"), "com_acme_elf-v1");
}

#[test]
fn test_jsonrpc_lifecycle_protocol_versions_and_error_semantics() {
    let dir = create_temp_dir("hexing_mcp_jsonrpc_lifecycle");
    let path = create_temp_test_file(&dir, "sample.bin", b"0123456789abcdef");

    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, PluginManager::new());

    // 1. Negotiate 2024-11-05 (no structuredContent), send notifications, malformed JSON, unknown method/tool, ExecutionFailed
    let responses = run_jsonrpc_lines(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            r#"{not valid json"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"unknown/method"}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"does_not_exist","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"read_viewport","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_available_views","arguments":{}}}"#,
        ],
    );

    // 10 lines in, 2 notifications suppressed -> exactly 8 responses
    assert_eq!(responses.len(), 8);

    // id 1: initialize (includes TOON v4.4 instructions)
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], MCP_PROTOCOL_VERSION_DEFAULT);
    assert_eq!(responses[0]["result"]["capabilities"]["tools"]["listChanged"], true);
    assert!(responses[0]["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("TOON v4.4"));

    // id 2: ping
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"], serde_json::json!({}));

    // parse error -32700
    assert_eq!(responses[2]["id"], serde_json::Value::Null);
    assert_eq!(responses[2]["error"]["code"], JSONRPC_ERR_PARSE);

    // id 3: method not found -32601
    assert_eq!(responses[3]["id"], 3);
    assert_eq!(responses[3]["error"]["code"], JSONRPC_ERR_METHOD_NOT_FOUND);

    // id 4: missing tool name -32602
    assert_eq!(responses[4]["id"], 4);
    assert_eq!(responses[4]["error"]["code"], JSONRPC_ERR_INVALID_PARAMS);

    // id 5: unknown tool -32602
    assert_eq!(responses[5]["id"], 5);
    assert_eq!(responses[5]["error"]["code"], JSONRPC_ERR_INVALID_PARAMS);

    // id 6: ExecutionFailed -> normal JSON-RPC result with isError: true
    assert_eq!(responses[6]["id"], 6);
    assert!(responses[6].get("error").is_none());
    assert_eq!(responses[6]["result"]["isError"], true);
    assert_eq!(responses[6]["result"]["content"][0]["type"], "text");

    // id 7: 2024-11-05 suppresses structuredContent
    assert_eq!(responses[7]["id"], 7);
    assert!(responses[7]["result"].get("structuredContent").is_none());
    assert!(responses[7]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("core.hex_symbol"));

    // 2. Re-initialize with 2025-06-18 (default Pure TOON mode -> structuredContent omitted, TOON v4.4 valid!)
    let open_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "open_file", "arguments": { "path": path.to_str().unwrap() } }
    })
    .to_string();
    let v2_pure = run_jsonrpc_lines(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":8,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            &open_req,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"read_viewport","arguments":{"cols":16,"rows":2}}}"#,
        ],
    );
    assert_eq!(v2_pure.len(), 3);
    assert_eq!(v2_pure[0]["result"]["protocolVersion"], MCP_PROTOCOL_VERSION_STRUCTURED);
    assert!(v2_pure[1]["result"].get("structuredContent").is_none());
    let open_decoded: serde_json::Value = toon_format::decode_default(
        v2_pure[1]["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .expect("open_file Pure TOON must decode cleanly");
    assert_eq!(open_decoded["file_size"], 16);

    assert!(v2_pure[2]["result"].get("structuredContent").is_none());
    let vp_text = v2_pure[2]["result"]["content"][0]["text"].as_str().unwrap();
    let vp_decoded: serde_json::Value =
        toon_format::decode_default(vp_text).expect("read_viewport must decode as valid TOON v4.4");
    assert_eq!(vp_decoded["view"], "core.hex_symbol");
    assert_eq!(vp_decoded["length"], 16);
    assert_eq!(vp_decoded["rows"].as_array().unwrap().len(), 1);

    // 3. Opt-in --structured-content on 2025-06-18 -> structuredContent matches TOON text identically, still omitted on read_viewport
    server.set_emit_structured_content(true);
    let v2_optin = run_jsonrpc_lines(
        &mut server,
        &[
            &open_req,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"read_viewport","arguments":{"cols":16,"rows":2}}}"#,
        ],
    );
    assert_eq!(v2_optin[0]["result"]["structuredContent"]["file_size"], 16);
    let optin_decoded: serde_json::Value = toon_format::decode_default(
        v2_optin[0]["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(optin_decoded, v2_optin[0]["result"]["structuredContent"]);
    assert!(v2_optin[1]["result"].get("structuredContent").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_dynamic_plugin_mcp_view_tools_list_changed_and_live_bytes() {
    unsafe extern "C" fn inspect_bytes_tool(
        _: *mut c_void,
        bytes_ptr: *const u8,
        bytes_len: u64,
        offset: u64,
        tool_name: FFISlice,
        args_json: FFISlice,
        out_slice: *mut FFISlice,
        _: *const FFIByteSource,
    ) -> FFIStatus {
        let bytes = if bytes_ptr.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(bytes_ptr, bytes_len as usize) }
        };
        let tool = unsafe { tool_name.as_str() }.unwrap_or("");
        let args = unsafe { args_json.as_str() }.unwrap_or("{}");
        let first_four: String = bytes
            .iter()
            .take(4)
            .map(|b| format!("{:02x}", b))
            .collect();
        let payload = serde_json::json!({
            "tool": tool,
            "cursor_offset": offset,
            "viewport_len": bytes.len(),
            "first_four_hex": first_four,
            "args_raw": args,
        })
        .to_string()
        .into_bytes();
        let ptr = payload.as_ptr();
        let len = payload.len() as u64;
        std::mem::forget(payload);
        unsafe {
            *out_slice = FFISlice { ptr, len };
        }
        FFIStatus::OK
    }

    unsafe extern "C" fn free_vec_slice(s: *mut FFISlice) {
        unsafe {
            if !(*s).ptr.is_null() {
                let _ = Vec::from_raw_parts(
                    (*s).ptr as *mut u8,
                    (*s).len as usize,
                    (*s).len as usize,
                );
            }
        }
    }

    let dir = create_temp_dir("hexing_mcp_dynamic_plugin");
    let path = create_temp_test_file(&dir, "elf.bin", b"\x7fELF0123456789abcdef");

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();

    let mut vtable = make_mock_plugin_vtable();
    vtable.invoke_tool = inspect_bytes_tool;
    vtable.free_slice = free_vec_slice;

    let desc = PluginDescriptor {
        id: "com.acme.elf".to_string(),
        name: "ELF Inspector".to_string(),
        description: "Inspects ELF headers".to_string(),
        file_path: PathBuf::from("libelf.so"),
        mcp_tool_json_schema: serde_json::json!({
            "tools": [
                {
                    "name": "decode.header",
                    "description": "Decodes the ELF header from active viewport bytes",
                    "inputSchema": { "type": "object", "properties": {} }
                }
            ]
        })
        .to_string(),
        panes: Vec::new(),
        is_builtin: false,
    };

    let mut inst: u32 = 42;
    let plugin = Arc::new(NativePlugin::new_in_process(
        desc,
        vtable,
        &mut inst as *mut u32 as *mut c_void,
    ));

    let mut plugin_mgr = PluginManager::new();
    plugin_mgr.register_plugin(plugin);

    let mut server = McpServer::new(engine, plugin_mgr);
    // Verify Pure TOON auto-encoding of plugin JSON works when emit_structured_content is false (default)
    server.set_emit_structured_content(false);
    let pure_plugin_res = run_jsonrpc_lines(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":100,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":1001,"method":"tools/call","params":{"name":"navigate_offset","arguments":{"offset":0,"cols":16,"rows":2}}}"#,
            r#"{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"com.acme.elf"}}}"#,
            r#"{"jsonrpc":"2.0","id":102,"method":"tools/call","params":{"name":"com_acme_elf__decode_header","arguments":{"verbose":true}}}"#,
            r#"{"jsonrpc":"2.0","id":103,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"core.hex_symbol"}}}"#,
        ],
    );
    // idx 0=init, 1=nav, 2=set_view_mode, 3=notif, 4=plugin_tool, 5=set_view_mode, 6=notif
    assert!(pure_plugin_res[4]["result"].get("structuredContent").is_none());
    let plugin_toon_text = pure_plugin_res[4]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let plugin_decoded: serde_json::Value = toon_format::decode_default(plugin_toon_text)
        .expect("C-ABI plugin JSON output must be auto-encoded to valid TOON v4.4");
    assert_eq!(plugin_decoded["tool"], "decode.header");
    assert_eq!(plugin_decoded["first_four_hex"], "7f454c46");

    // Now enable --structured-content and verify full dual-output parity
    server.set_emit_structured_content(true);
    let responses = run_jsonrpc_lines(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"navigate_offset","arguments":{"offset":4,"cols":16,"rows":2}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"com.acme.elf"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"com_acme_elf__decode_header","arguments":{"verbose":true}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"core.hex_symbol"}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#,
        ],
    );

    // 8 requests + 2 notifications/tools/list_changed = 10 JSON-RPC messages
    assert_eq!(responses.len(), 10);

    // Stage 3B: 18 core tools + 1 always-visible loaded plugin tool = 19 immediately
    let init_instr = responses[0]["result"]["instructions"].as_str().unwrap();
    assert!(init_instr.contains("com_acme_elf__decode_header"));
    let tools_before = responses[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_before.len(), 19);
    assert!(tools_before
        .iter()
        .any(|t| t["name"] == "com_acme_elf__decode_header"));

    // set_view_mode response (idx 3) summarizes active view tools, followed by notification (idx 4)
    assert_eq!(responses[3]["id"], 4);
    assert!(responses[3]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("com_acme_elf__decode_header"));
    assert_eq!(
        responses[3]["result"]["structuredContent"]["active_view_tools"],
        serde_json::json!(["com_acme_elf__decode_header"])
    );
    assert_eq!(responses[4]["method"], "notifications/tools/list_changed");
    assert!(responses[4].get("id").is_none());

    // tools/list after switching (idx 5) keeps all 18 core + 1 plugin = 19 tools
    let tools_after = responses[5]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_after.len(), 19);
    assert!(tools_after
        .iter()
        .any(|t| t["name"] == "com_acme_elf__decode_header"));

    // Invoking plugin tool (idx 6) receives REAL viewport bytes (\x7fELF) and viewport_start_offset (0)
    assert_eq!(responses[6]["id"], 6);
    let sc = &responses[6]["result"]["structuredContent"];
    assert_eq!(sc["tool"], "decode.header");
    assert_eq!(sc["cursor_offset"], 0);
    assert_eq!(sc["viewport_len"], 20);
    assert_eq!(sc["first_four_hex"], "7f454c46");

    // Switching back emits notification (idx 8) while plugin tool remains callable & visible (idx 9)
    assert_eq!(responses[8]["method"], "notifications/tools/list_changed");
    let tools_restored = responses[9]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_restored.len(), 19);
    assert!(tools_restored
        .iter()
        .any(|t| t["name"] == "com_acme_elf__decode_header"));

    // Verify plugin tool can be called directly with explicit offset/length WITHOUT switching views
    let direct_call = server
        .handle_tool_call(
            "com_acme_elf__decode_header",
            serde_json::json!({ "offset": 0, "length": 8, "verbose": true }),
        )
        .unwrap();
    assert_eq!(direct_call["structuredContent"]["first_four_hex"], "7f454c46");
    assert_eq!(direct_call["structuredContent"]["viewport_len"], 8);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_core_agent_tools_open_file_file_info_search_and_navigate_offset() {
    let base = create_temp_dir("hexing_mcp_core_agent_tools");
    let ws = base.join("workspace");
    let outside = base.join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    // Build payload with repeated text + hex bytes + text looking like hex pairs ("ab cd")
    let mut data = Vec::new();
    data.extend_from_slice(b"HEADER ");
    data.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    data.extend_from_slice(b" ab cd ");
    for _ in 0..60 {
        data.extend_from_slice(b"NEEDLE_");
    }
    let inside_file = create_temp_test_file(&ws, "target.bin", &data);
    let outside_file = create_temp_test_file(&outside, "secret.bin", b"secret");

    let engine = FileEngine::new(ws.clone(), 16384);
    let mut server = McpServer::new(engine, PluginManager::new());
    server.protocol_version = MCP_PROTOCOL_VERSION_STRUCTURED.to_string();
    server.set_emit_structured_content(true);

    // 1. file_info before opening a file
    let info_empty = server.handle_tool_call("file_info", serde_json::json!({})).unwrap();
    assert_eq!(info_empty["structuredContent"]["file_open"], false);
    assert_eq!(info_empty["structuredContent"]["file_path"], serde_json::Value::Null);

    // 2. navigate_offset and search fail cleanly with ExecutionFailed when no file is open
    assert!(server
        .handle_tool_call("navigate_offset", serde_json::json!({ "offset": 0 }))
        .is_err());
    assert!(server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "NEEDLE", "mode": "text" })
        )
        .is_err());

    // 3. open_file outside workspace or via `..` traversal is rejected
    assert!(server
        .handle_tool_call("open_file", serde_json::json!({ "path": outside_file.to_str().unwrap() }))
        .is_err());
    assert!(server
        .handle_tool_call("open_file", serde_json::json!({ "path": "../outside/secret.bin" }))
        .is_err());

    // 4. open_file inside workspace succeeds with initial offset
    let opened = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "target.bin", "offset": 7 }),
        )
        .unwrap();
    assert_eq!(opened["structuredContent"]["file_size"], data.len() as u64);
    assert_eq!(opened["structuredContent"]["cursor_offset"], 7);

    // 5. file_info after opening
    let info_open = server.handle_tool_call("file_info", serde_json::json!({})).unwrap();
    assert_eq!(info_open["structuredContent"]["file_open"], true);
    assert_eq!(info_open["structuredContent"]["file_size"], data.len() as u64);
    assert_eq!(info_open["structuredContent"]["cursor_offset"], 7);
    assert!(info_open["structuredContent"]["file_path"]
        .as_str()
        .unwrap()
        .ends_with("target.bin"));

    // 6. search hex mode (various hex input formats)
    for hex_q in ["DE AD BE EF", "0xdeadbeef", r"\xde\xad\xbe\xef"] {
        let res = server
            .handle_tool_call("search", serde_json::json!({ "query": hex_q, "mode": "hex" }))
            .unwrap();
        assert_eq!(res["structuredContent"]["match_count"], 1);
        assert_eq!(res["structuredContent"]["matches"][0]["offset"], 7);
        assert_eq!(res["structuredContent"]["matches"][0]["length"], 4);
    }

    // 7. search text mode for hex-looking text ("ab cd") matches literal ASCII, not bytes 0xab 0xcd
    let text_hex_like = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "ab cd", "mode": "text" }),
        )
        .unwrap();
    assert_eq!(text_hex_like["structuredContent"]["match_count"], 1);
    assert_eq!(text_hex_like["structuredContent"]["matches"][0]["offset"], 12);
    assert_eq!(text_hex_like["structuredContent"]["matches"][0]["length"], 5);

    // 8. search bounded max_matches (including max_matches: 1 and clamping above MAX_MCP_SEARCH_MATCHES)
    let one = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "NEEDLE", "mode": "text", "max_matches": 1 }),
        )
        .unwrap();
    assert_eq!(one["structuredContent"]["match_count"], 1);
    assert_eq!(one["structuredContent"]["truncated"], true);

    let capped = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "NEEDLE", "mode": "text", "max_matches": 999 }),
        )
        .unwrap();
    assert_eq!(
        capped["structuredContent"]["match_count"],
        MAX_MCP_SEARCH_MATCHES
    );
    assert_eq!(capped["structuredContent"]["truncated"], true);
    assert_eq!(server.engine.grep_state.matches.len(), MAX_MCP_SEARCH_MATCHES);

    // 9. search start_offset filters forward matches
    let later_offset = 100u64;
    let from_mid = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "NEEDLE",
                "mode": "text",
                "start_offset": later_offset,
                "max_matches": 5
            }),
        )
        .unwrap();
    let mid_matches = from_mid["structuredContent"]["matches"].as_array().unwrap();
    assert_eq!(mid_matches.len(), 5);
    assert!(mid_matches
        .iter()
        .all(|m| m["offset"].as_u64().unwrap() >= later_offset));

    // 10. search invalid mode / invalid hex returns InvalidArgs (mapped to -32602 over JSON-RPC)
    let bad_resp = run_jsonrpc_lines(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"search","arguments":{"query":"ZZ","mode":"hex"}}}"#,
            r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"search","arguments":{"query":"abc","mode":"binary"}}}"#,
        ],
    );
    assert_eq!(bad_resp[0]["error"]["code"], JSONRPC_ERR_INVALID_PARAMS);
    assert_eq!(bad_resp[1]["error"]["code"], JSONRPC_ERR_INVALID_PARAMS);

    // 11. navigate_offset: in-bounds, clamped past-EOF, and include_viewport=true
    let nav_in = server
        .handle_tool_call(
            "navigate_offset",
            serde_json::json!({ "offset": 12, "cols": 16, "rows": 2, "include_viewport": true }),
        )
        .unwrap();
    assert_eq!(nav_in["structuredContent"]["cursor_offset"], 12);
    assert_eq!(nav_in["structuredContent"]["clamped"], false);
    assert_eq!(nav_in["structuredContent"]["file_size"], data.len() as u64);
    let nav_text = nav_in["content"][0]["text"].as_str().unwrap();
    let nav_decoded: serde_json::Value = toon_format::decode_default(nav_text)
        .expect("navigate_offset(include_viewport=true) must decode as single valid TOON v4.4 doc");
    assert_eq!(nav_decoded["cursor_offset"], 12);
    assert_eq!(nav_decoded["viewport"]["view"], "core.hex_symbol");
    assert!(!nav_decoded["viewport"]["rows"].as_array().unwrap().is_empty());
    assert!(nav_in["structuredContent"].get("viewport").is_none());

    // 11b. Track 4: search without start_offset scans from offset 0 by default (finds 0xDEADBEEF at 7)
    let from_start = server
        .handle_tool_call("search", serde_json::json!({ "query": "DE AD BE EF", "mode": "hex" }))
        .unwrap();
    assert_eq!(from_start["structuredContent"]["start_offset"], 0);
    assert_eq!(from_start["structuredContent"]["match_count"], 1);
    assert_eq!(from_start["structuredContent"]["matches"][0]["offset"], 7);

    // 11b2. Opt-in from_cursor=true starts at current cursor_offset (12, past 0xDEADBEEF at 7)
    let from_cursor = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "DE AD BE EF", "mode": "hex", "from_cursor": true }),
        )
        .unwrap();
    assert_eq!(from_cursor["structuredContent"]["start_offset"], 12);
    assert_eq!(from_cursor["structuredContent"]["match_count"], 0);

    // 11c. Engine directly clamps past-EOF offset in open_file_at_offset (TUI/MCP symmetry)
    let mut direct_engine = FileEngine::new(ws.clone(), 16384);
    direct_engine.open_file_at_offset(&inside_file, 999_999).unwrap();
    assert_eq!(direct_engine.cursor_offset, (data.len() - 1) as u64);

    let nav_eof = server
        .handle_tool_call("navigate_offset", serde_json::json!({ "offset": 999_999 }))
        .unwrap();
    assert_eq!(nav_eof["structuredContent"]["cursor_offset"], (data.len() - 1) as u64);
    assert_eq!(nav_eof["structuredContent"]["clamped"], true);

    // 12. Opt-in workspace escape hatch permits opening outside_file via open_file
    server.engine.set_workspace_boundary_enforcement(false);
    let escaped = server
        .handle_tool_call("open_file", serde_json::json!({ "path": outside_file.to_str().unwrap() }))
        .unwrap();
    assert_eq!(escaped["structuredContent"]["file_size"], 6);

    let _ = inside_file;
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_mcp_multi_slot_ambient_isolation_and_pin_region() {
    let dir = create_temp_dir("hexing_mcp_multislot_pins");
    let file_a = create_temp_test_file(&dir, "alpha.bin", b"ALPHA_HEADER_0123456789_ALPHA_TAIL");
    let file_b = create_temp_test_file(&dir, "beta.bin", b"BETA_PAYLOAD_DEADBEEF_BETA_MARKER_END");

    let engine = FileEngine::new(dir.clone(), 64 * 1024);
    let mut server = McpServer::new(engine, PluginManager::new());

    // 1. tools/list advertises all 4 new slot/pin tools
    let names: Vec<String> = server
        .tool_schemas()
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    for expected in ["list_slots", "close_slot", "pin_region", "unpin_region"] {
        assert!(names.contains(&expected.to_string()), "Missing tool {}", expected);
    }

    // 2. Open s1 (Focus) and s2 (Ambient, explicit PagedPread)
    let open1 = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "alpha.bin", "offset": 6, "focus": true }),
        )
        .unwrap();
    let d1: serde_json::Value =
        toon_format::decode_default(open1["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d1["slot_id"], "s1");
    assert_eq!(d1["focused"], true);
    assert_eq!(d1["cursor_offset"], 6);

    let open2 = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "beta.bin", "backing": "pread", "focus": false }),
        )
        .unwrap();
    let d2: serde_json::Value =
        toon_format::decode_default(open2["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d2["slot_id"], "s2");
    assert_eq!(d2["focused"], false);
    assert_eq!(d2["backing"], "pread");

    // 3. Ambient set_view_mode, navigate_offset, search, read_viewport on s2 leave Focus s1 untouched
    let _ = server
        .handle_tool_call(
            "set_view_mode",
            serde_json::json!({ "slot_id": "s2", "view_id": "core.plain_text" }),
        )
        .unwrap();
    assert_eq!(server.engine.transformer.id(), "core.hex_symbol");

    let nav2 = server
        .handle_tool_call(
            "navigate_offset",
            serde_json::json!({ "slot_id": "s2", "offset": 13, "cols": 16, "rows": 2, "include_viewport": true }),
        )
        .unwrap();
    let nav2_dec: serde_json::Value =
        toon_format::decode_default(nav2["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(nav2_dec["slot_id"], "s2");
    assert_eq!(nav2_dec["cursor_offset"], 13);
    assert_eq!(nav2_dec["viewport"]["view"], "core.plain_text");
    assert_eq!(server.engine.cursor_offset, 6);

    let search2 = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "slot_id": "s2", "query": "MARKER", "mode": "text", "start_offset": 0 }),
        )
        .unwrap();
    let search2_dec: serde_json::Value =
        toon_format::decode_default(search2["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(search2_dec["slot_id"], "s2");
    assert_eq!(search2_dec["match_count"], 1);
    assert!(server.engine.grep_state.matches.is_empty());

    // 4. pin_region on s2 (PagedPread) copies slice into private RAM & reports via list_slots / file_info
    let pin_res = server
        .handle_tool_call(
            "pin_region",
            serde_json::json!({ "slot_id": "s2", "offset": 13, "len": 8, "label": "magic" }),
        )
        .unwrap();
    let pin_dec: serde_json::Value =
        toon_format::decode_default(pin_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pin_dec["slot_id"], "s2");
    assert_eq!(pin_dec["pin_id"], "p1");
    assert_eq!(pin_dec["len"], 8);

    let list_res = server.handle_tool_call("list_slots", serde_json::json!({})).unwrap();
    let list_dec: serde_json::Value =
        toon_format::decode_default(list_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_dec["focus_slot_id"], "s1");
    assert_eq!(list_dec["slot_count"], 2);
    assert_eq!(list_dec["slots"].as_array().unwrap().len(), 2);

    // 5. Mutate beta.bin on disk -> file_info(s2) flags stale, unpin_region releases RAM
    std::fs::write(&file_b, b"OVERWRITTEN_CONTENT_FOR_STALE_DETECTION_TEST").unwrap();
    let info2 = server
        .handle_tool_call("file_info", serde_json::json!({ "slot_id": "s2" }))
        .unwrap();
    let info2_dec: serde_json::Value =
        toon_format::decode_default(info2["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info2_dec["stale"], true);
    assert_eq!(info2_dec["pinned_bytes"], 8);

    let unpin_res = server
        .handle_tool_call(
            "unpin_region",
            serde_json::json!({ "slot_id": "s2", "pin_id": "p1" }),
        )
        .unwrap();
    let unpin_dec: serde_json::Value =
        toon_format::decode_default(unpin_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(unpin_dec["removed_count"], 1);

    // 6. close_slot on s1 promotes s2 to Focus and syncs its PlainText view
    let close1 = server
        .handle_tool_call("close_slot", serde_json::json!({ "slot_id": "s1" }))
        .unwrap();
    let close1_dec: serde_json::Value =
        toon_format::decode_default(close1["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(close1_dec["closed_slot_id"], "s1");
    assert_eq!(close1_dec["focus_slot_id"], "s2");
    assert_eq!(close1_dec["open_slots"], 1);
    assert_eq!(server.engine.transformer.id(), "core.plain_text");

    let _ = file_a;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_option_c_resumable_search_progress_and_cancel() {
    let dir = create_temp_dir("hexing_mcp_option_c_search");
    // Build a 10 MiB PagedPread file spanning multiple 4 MiB chunks with known markers.
    let total_size = 10 * 1024 * 1024;
    let mut blob = vec![b'.'; total_size];
    let marker_offsets = [128usize, 4 * 1024 * 1024 - 4, 8 * 1024 * 1024 - 3, total_size - 64];
    for &off in &marker_offsets {
        blob[off..off + 8].copy_from_slice(b"FINDME99");
    }
    let _big_path = create_temp_test_file(&dir, "giant_stream.bin", &blob);

    let engine = FileEngine::new(dir.clone(), 64 * 1024);
    let mut server = McpServer::new(engine, PluginManager::new());

    // Open in explicit PagedPread mode
    let _ = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "giant_stream.bin", "backing": "pread", "focus": true }),
        )
        .unwrap();

    // 1. Resumable forward pagination with max_scan_bytes = 4 MiB (hits boundary-straddling markers!)
    let mut found_fwd = Vec::new();
    let mut next = Some(0u64);
    let mut slices = 0usize;
    while let Some(off) = next {
        slices += 1;
        assert!(slices < 10, "forward Option C loop did not terminate");
        let resp = server
            .handle_tool_call(
                "search",
                serde_json::json!({
                    "query": "FINDME99",
                    "mode": "text",
                    "direction": "forward",
                    "start_offset": off,
                    "max_matches": 20,
                    "max_scan_bytes": 4 * 1024 * 1024,
                    "timeout_ms": 0
                }),
            )
            .unwrap();
        let dec: serde_json::Value =
            toon_format::decode_default(resp["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(dec["direction"], "forward");
        if let Some(arr) = dec["matches"].as_array() {
            for item in arr {
                found_fwd.push(item["offset"].as_u64().unwrap());
            }
        }
        if dec["done"] == true {
            assert_eq!(dec["stop_reason"], "eof");
            assert_eq!(dec["truncated"], false);
            assert!(dec["next_offset"].is_null());
            next = None;
        } else {
            assert_eq!(dec["truncated"], true);
            next = dec["next_offset"].as_u64();
            assert!(next.is_some());
        }
    }
    let expected: Vec<u64> = marker_offsets.iter().map(|&o| o as u64).collect();
    assert_eq!(found_fwd, expected);
    assert!(slices >= 3, "Expected multi-slice forward pagination");

    // 2. Resumable backward pagination from EOF to BOF
    let mut found_bwd = Vec::new();
    let mut bwd_next = Some(total_size as u64);
    let mut bwd_slices = 0usize;
    while let Some(off) = bwd_next {
        bwd_slices += 1;
        assert!(bwd_slices < 10, "backward Option C loop did not terminate");
        let resp = server
            .handle_tool_call(
                "search",
                serde_json::json!({
                    "query": "FINDME99",
                    "mode": "text",
                    "direction": "backward",
                    "start_offset": off,
                    "max_matches": 20,
                    "max_scan_bytes": 4 * 1024 * 1024,
                    "timeout_ms": 0
                }),
            )
            .unwrap();
        let dec: serde_json::Value =
            toon_format::decode_default(resp["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(dec["direction"], "backward");
        if let Some(arr) = dec["matches"].as_array() {
            for item in arr {
                found_bwd.push(item["offset"].as_u64().unwrap());
            }
        }
        if dec["done"] == true {
            assert_eq!(dec["stop_reason"], "bof");
            assert!(dec["next_offset"].is_null());
            bwd_next = None;
        } else {
            bwd_next = dec["next_offset"].as_u64();
            assert!(bwd_next.is_some());
        }
    }
    found_bwd.sort();
    assert_eq!(found_bwd, expected);

    // 3. Live notifications/progress & notifications/cancelled over run_stdio
    let req_progress = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 101,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "FINDME99",
                "mode": "text",
                "start_offset": 0,
                "max_scan_bytes": 0,
                "timeout_ms": 0
            },
            "_meta": { "progressToken": "scan-tok-1" }
        }
    });
    // Send pre-queued notifications/cancelled BEFORE request 102 to test early-cancel race safety!
    let cancel_102 = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 102, "reason": "user aborted" }
    });
    let req_cancelled = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 102,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "FINDME99",
                "mode": "text",
                "start_offset": 512,
                "max_scan_bytes": 0,
                "timeout_ms": 0
            }
        }
    });
    let input_lines = format!("{}\n{}\n{}\n", req_progress, cancel_102, req_cancelled);
    let mut output_buf = Vec::new();
    server
        .run_stdio(std::io::Cursor::new(input_lines.into_bytes()), &mut output_buf)
        .unwrap();

    let out_str = String::from_utf8(output_buf).unwrap();
    let msgs: Vec<serde_json::Value> = out_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();

    let progress_notifs: Vec<&serde_json::Value> = msgs
        .iter()
        .filter(|m| m.get("method").and_then(|v| v.as_str()) == Some("notifications/progress"))
        .collect();
    assert!(
        progress_notifs.len() >= 2,
        "Expected live notifications/progress frames per 4 MiB chunk, got {}",
        progress_notifs.len()
    );
    assert_eq!(progress_notifs[0]["params"]["progressToken"], "scan-tok-1");

    let resp_101 = msgs.iter().find(|m| m.get("id") == Some(&serde_json::json!(101))).unwrap();
    let dec_101: serde_json::Value = toon_format::decode_default(
        resp_101["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(dec_101["match_count"], 4);
    assert_eq!(dec_101["stop_reason"], "eof");

    let resp_102 = msgs.iter().find(|m| m.get("id") == Some(&serde_json::json!(102))).unwrap();
    let dec_102: serde_json::Value = toon_format::decode_default(
        resp_102["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(dec_102["stop_reason"], "cancelled");
    assert_eq!(dec_102["done"], false);
    assert_eq!(dec_102["next_offset"], 512);

    let _ = std::fs::remove_dir_all(&dir);
}


struct ChannelReader {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: std::sync::mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let avail = self.buf.len() - self.pos;
        let n = avail.min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct GatedLineWriter {
    tx: std::sync::mpsc::Sender<String>,
    pending: Vec<u8>,
    gate_rx: Option<std::sync::mpsc::Receiver<()>>,
    gated_once: bool,
}

impl std::io::Write for GatedLineWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
            if !line.is_empty() {
                let is_progress = line.contains("notifications/progress");
                let _ = self.tx.send(line);
                if is_progress && !self.gated_once {
                    self.gated_once = true;
                    if let Some(ref rx) = self.gate_rx {
                        let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
                    }
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct BrokenPipeWriter;

impl std::io::Write for BrokenPipeWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated broken pipe",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated broken pipe",
        ))
    }
}

#[test]
fn test_mcp_live_inflight_cancel_escaped_slash_and_progress_ordering() {
    let dir = std::env::temp_dir().join("hexing_mcp_live_cancel_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let big_file = dir.join("live_12m.bin");
    // 12 MiB file -> 3 x 4 MiB chunks in PagedPread mode
    let f = std::fs::File::create(&big_file).unwrap();
    f.set_len(12 * 1024 * 1024).unwrap();
    drop(f);

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.set_backing_config(hexing_unit::backing::BackingConfig {
        mode: hexing_unit::backing::BackingMode::PagedPread,
        ..Default::default()
    });
    engine.open_file(&big_file).unwrap();
    let mut server = McpServer::new(engine, PluginManager::new());

    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
    let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();

    let reader = BufReader::new(ChannelReader::new(in_rx));
    let writer = GatedLineWriter {
        tx: out_tx,
        pending: Vec::new(),
        gate_rx: Some(gate_rx),
        gated_once: false,
    };

    let server_thread = std::thread::spawn(move || server.run_stdio(reader, writer));

    // Send search request id=501 with progressToken
    let req_501 = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 501,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "NEVER_PRESENT_NEEDLE",
                "mode": "text",
                "start_offset": 0,
                "max_scan_bytes": 0,
                "timeout_ms": 0
            },
            "_meta": { "progressToken": "live-tok-501" }
        }
    });
    in_tx
        .send(format!("{}\n", req_501).into_bytes())
        .unwrap();

    // 1. First frame received MUST be a live notifications/progress BEFORE the final response
    let first_line = out_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("expected live progress notification");
    let first_msg: serde_json::Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(first_msg["method"], "notifications/progress");
    assert_eq!(first_msg["params"]["progressToken"], "live-tok-501");

    // 2. While search is paused mid-flight at chunk 1, send RFC-8259 escaped notifications\/cancelled!
    let escaped_cancel = r#"{"jsonrpc":"2.0","method":"notifications\/cancelled","params":{"requestId":501,"reason":"live abort"}}"#;
    in_tx
        .send(format!("{}\n", escaped_cancel).into_bytes())
        .unwrap();
    // Give reader thread a brief moment to flip ActiveCancelTracker, then release chunk 1 gate
    std::thread::sleep(std::time::Duration::from_millis(25));
    let _ = gate_tx.send(());

    // Close stdin and wait for final response
    drop(in_tx);
    server_thread.join().unwrap().unwrap();

    let mut remaining: Vec<serde_json::Value> = Vec::new();
    while let Ok(line) = out_rx.try_recv() {
        remaining.push(serde_json::from_str(&line).unwrap());
    }
    let resp_501 = remaining
        .iter()
        .find(|m| m.get("id") == Some(&serde_json::json!(501)))
        .expect("expected response for id=501");
    let dec: serde_json::Value = toon_format::decode_default(
        resp_501["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(dec["stop_reason"], "cancelled");
    assert_eq!(dec["done"], false);
    assert_eq!(dec["next_offset"], 4 * 1024 * 1024);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_broken_pipe_exits_without_hanging_on_blocking_stdin() {
    let dir = std::env::temp_dir().join("hexing_mcp_broken_pipe_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = FileEngine::new(dir.clone(), 1024);
    let mut server = McpServer::new(engine, PluginManager::new());

    // Keep in_tx ALIVE (simulating blocking stdin that never reaches EOF)
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    in_tx
        .send(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}
"#.to_vec())
        .unwrap();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(ChannelReader::new(in_rx));
        let res = server.run_stdio(reader, BrokenPipeWriter);
        let _ = done_tx.send(res);
    });

    let res = done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("run_stdio deadlocked waiting on blocking stdin after BrokenPipe");
    assert!(res.is_err());
    assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);

    drop(in_tx);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_strict_arg_validation_utf8_recovery_and_late_cancel_safety() {
    let dir = std::env::temp_dir().join("hexing_mcp_strict_args_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("sample.bin");
    std::fs::write(&sample, b"hello world 41 42 hello").unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&sample).unwrap();
    let mut server = McpServer::new(engine, PluginManager::new());

    // 1. OOM / invalid bounds on read_viewport and navigate_offset are rejected with InvalidArgs
    assert!(matches!(
        server.handle_tool_call("read_viewport", serde_json::json!({ "cols": 0 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call("read_viewport", serde_json::json!({ "cols": 100_000 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call("read_viewport", serde_json::json!({ "cols": 1024, "rows": 1024 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call("search", serde_json::json!({ "query": "hello", "mode": "text", "max_matches": 0 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call("search", serde_json::json!({ "query": "hello", "mode": "text", "start_offset": -1 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call("open_file", serde_json::json!({ "path": "sample.bin", "backing": 123 })),
        Err(hexing_unit::mcp::McpError::InvalidArgs(_))
    ));

    // 2. Late cancel for a finished request ID must NOT poison a reused request ID
    let r1 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 77,
        "method": "tools/call",
        "params": { "name": "search", "arguments": { "query": "hello", "mode": "text" } }
    }));
    assert_eq!(r1.len(), 1);
    let late_cancel = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 77 }
    }));
    assert!(late_cancel.is_empty());
    let r2 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 77,
        "method": "tools/call",
        "params": { "name": "search", "arguments": { "query": "hello", "mode": "text" } }
    }));
    let dec2: serde_json::Value = toon_format::decode_default(
        r2[0]["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(dec2["stop_reason"], "eof");
    assert_eq!(dec2["match_count"], 2);

    // 3. Invalid UTF-8 line over run_stdio emits JSON-RPC -32700 Parse Error and keeps serving
    let mut raw_stream = Vec::new();
    raw_stream.extend_from_slice(&[0xFF, 0xFE, b'\n']);
    raw_stream.extend_from_slice(br#"{"jsonrpc":"2.0","id":88,"method":"ping"}
"#);
    let mut out = Vec::new();
    server.run_stdio(Cursor::new(raw_stream), &mut out).unwrap();
    let lines: Vec<serde_json::Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["id"], 88);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_track3_schemas_cross_slot_search_range_and_validation() {
    let dir = std::env::temp_dir().join(format!("hexing_mcp_t3_search_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("one.bin");
    let f2 = dir.join("two.bin");
    std::fs::write(&f1, b"AAAA_NEEDLE_BBBB_NEEDLE_CCCC").unwrap();
    std::fs::write(&f2, b"ZZZZ_NEEDLE_YYYY").unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&f1).unwrap();
    engine
        .open_slot_with_options(&f2, None, None, None, false)
        .unwrap();
    let mut server = McpServer::new(engine, PluginManager::new());
    server.set_emit_structured_content(true);
    let _ = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18" }
    }));

    // tools/list advertises compare_slots and Track 3 search properties
    let list_res = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list"
    }));
    let tools = list_res[0]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "compare_slots"));
    let search_schema = tools.iter().find(|t| t["name"] == "search").unwrap();
    let props = search_schema["inputSchema"]["properties"].as_object().unwrap();
    assert!(props.contains_key("scope"));
    assert!(props.contains_key("slot_ids"));
    assert!(props.contains_key("resume_slot_id"));
    assert!(props.contains_key("end_offset"));

    // 1. Single-slot range-clamped search with omitted start_offset defaults to 0 (not cursor!)
    server.engine.cursor_offset = 20;
    let range_res = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "NEEDLE",
                "mode": "text",
                "end_offset": 14
            }
        }
    }));
    let sc = &range_res[0]["result"]["structuredContent"];
    assert_eq!(sc["match_count"], 1);
    assert_eq!(sc["matches"][0]["offset"], 5);

    // 2. Multi-slot search with scope="all_slots" and max_matches=1 pagination
    let p1 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "NEEDLE",
                "mode": "text",
                "scope": "all_slots",
                "max_matches": 1
            }
        }
    }));
    let sc1 = &p1[0]["result"]["structuredContent"];
    assert_eq!(sc1["scope"], "all_slots");
    assert_eq!(sc1["done"], false);
    assert_eq!(sc1["matches"][0]["slot_id"], "s1");
    assert_eq!(sc1["matches"][0]["offset"], 5);
    let text1 = p1[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text1.contains("matches[1\t]{slot_id\toffset\tlength\tend}:"));

    let next_slot = sc1["next_slot_id"].as_str().unwrap().to_string();
    let next_off = sc1["next_offset"].as_u64().unwrap();
    let p2 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "query": "NEEDLE",
                "mode": "text",
                "scope": "all_slots",
                "resume_slot_id": next_slot,
                "start_offset": next_off,
                "max_matches": 10
            }
        }
    }));
    let sc2 = &p2[0]["result"]["structuredContent"];
    assert_eq!(sc2["done"], true);
    assert_eq!(sc2["match_count"], 2);
    assert_eq!(sc2["matches"][0]["slot_id"], "s1");
    assert_eq!(sc2["matches"][0]["offset"], 17);
    assert_eq!(sc2["matches"][1]["slot_id"], "s2");
    assert_eq!(sc2["matches"][1]["offset"], 5);

    // 3. Strict validation rejections
    let invalid_cases = [
        serde_json::json!({"query": "x", "mode": "text", "slot_id": "s1", "slot_ids": ["s1"]}),
        serde_json::json!({"query": "x", "mode": "text", "slot_id": "s1", "scope": "all_slots"}),
        serde_json::json!({"query": "x", "mode": "text", "scope": "all_slots", "end_offset": 10}),
        serde_json::json!({"query": "x", "mode": "text", "resume_slot_id": "s1", "start_offset": 0}),
        serde_json::json!({"query": "x", "mode": "text", "scope": "all_slots", "resume_slot_id": "s1"}),
        serde_json::json!({"query": "x", "mode": "text", "slot_ids": ["s1"], "resume_slot_id": "s2", "start_offset": 0}),
        serde_json::json!({"query": "x", "mode": "text", "slot_ids": ["s1", "s1"]}),
        serde_json::json!({"query": "x", "mode": "text", "start_offset": 20, "end_offset": 10, "direction": "forward"}),
        serde_json::json!({"query": "x", "mode": "text", "start_offset": 10, "end_offset": 20, "direction": "backward"}),
    ];
    for (idx, bad_args) in invalid_cases.iter().enumerate() {
        let resp = server.process_request(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 100 + idx,
            "method": "tools/call",
            "params": { "name": "search", "arguments": bad_args }
        }));
        assert!(
            resp[0].get("error").is_some(),
            "case {} should return JSON-RPC InvalidParams: {:?}",
            idx,
            resp[0]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_compare_slots_toon_tabular_pagination_same_slot_and_derived_visibility() {
    let dir = std::env::temp_dir().join(format!("hexing_mcp_t3_diff_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("a.bin");
    let mut a = vec![0x10u8; 256];
    let mut b = a.clone();
    b[10] = 0xAA;
    b[11] = 0xBB;
    b[100] = 0xCC;
    std::fs::write(&f1, &a).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&f1).unwrap();
    let d = engine
        .open_derived_slot(
            "patched.bin",
            std::sync::Arc::new(b),
            hexing_unit::slots::SlotOrigin {
                source_slot: Some(hexing_unit::slots::SlotId(1)),
                source_range: None,
                producer: "test.patcher".to_string(),
            },
            false,
        )
        .unwrap();
    assert_eq!(d.slot_id, hexing_unit::slots::SlotId(2));

    let mut server = McpServer::new(engine, PluginManager::new());
    server.set_emit_structured_content(true);
    let _ = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18" }
    }));

    // Verify list_slots and file_info surface is_derived
    let slots_res = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "list_slots", "arguments": {} }
    }));
    let slots_arr = slots_res[0]["result"]["structuredContent"]["slots"]
        .as_array()
        .unwrap();
    let s2_meta = slots_arr.iter().find(|s| s["slot_id"] == "s2").unwrap();
    assert_eq!(s2_meta["is_derived"], true);

    // Compare s1 vs derived s2 with max_diffs=1, then resume
    let c1 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "compare_slots",
            "arguments": {
                "slot_a": "s1",
                "slot_b": "s2",
                "max_diffs": 1,
                "preview_bytes": 16
            },
            "_meta": { "progressToken": "diff-tok-1" }
        }
    }));
    // Expect progress notification + response
    assert!(c1.iter().any(|m| m.get("method").and_then(|v| v.as_str()) == Some("notifications/progress")));
    let resp1 = c1.iter().find(|m| m.get("id") == Some(&serde_json::json!(3))).unwrap();
    let toon1 = resp1["result"]["content"][0]["text"].as_str().unwrap();
    assert!(toon1.contains("diffs[1\t]{offset_a\toffset_b\tlength\thex_a\thex_b}:"));
    assert!(toon1.contains("aabb"));

    let sc1 = &resp1["result"]["structuredContent"];
    assert_eq!(sc1["done"], false);
    assert_eq!(sc1["stop_reason"], "diff_limit");
    assert_eq!(sc1["diffs"][0]["offset_a"], 10);
    assert_eq!(sc1["diffs"][0]["length"], 2);
    assert_eq!(sc1["diffs"][0]["hex_a"], "1010");
    assert_eq!(sc1["diffs"][0]["hex_b"], "aabb");

    let c2 = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "compare_slots",
            "arguments": {
                "slot_a": "s1",
                "slot_b": "s2",
                "offset_a": sc1["next_offset_a"].as_u64().unwrap(),
                "offset_b": sc1["next_offset_b"].as_u64().unwrap(),
                "max_diffs": 10
            }
        }
    }));
    let sc2 = &c2[0]["result"]["structuredContent"];
    assert_eq!(sc2["done"], true);
    assert_eq!(sc2["diff_count"], 1);
    assert_eq!(sc2["diffs"][0]["offset_a"], 100);
    assert_eq!(sc2["diffs"][0]["hex_b"], "cc");

    // Same-slot comparison s1 vs s1 -> equal=true
    let same = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "compare_slots",
            "arguments": { "slot_a": "s1", "slot_b": "s1" }
        }
    }));
    assert_eq!(same[0]["result"]["structuredContent"]["equal"], true);
    assert_eq!(same[0]["result"]["structuredContent"]["diff_count"], 0);

    a[0] = 0;
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn test_mcp_compare_slots_validation_open_run_split_origin_and_growth_refresh() {
    let dir = std::env::temp_dir().join("hexing_mcp_track3_regressions");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fa = dir.join("a.bin");
    let fb = dir.join("b.bin");
    let mut a = vec![0x11u8; 100];
    let mut b = vec![0x11u8; 100];
    b[20..60].fill(0x22);
    std::fs::write(&fa, &a).unwrap();
    std::fs::write(&fb, &b).unwrap();

    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, PluginManager::new());
    server.set_emit_structured_content(true);
    let _ = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18" }
    }));

    // Empty file_info reports is_derived: false
    let empty_info = server.process_request(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "file_info", "arguments": {} }
    }));
    assert_eq!(empty_info[0]["result"]["structuredContent"]["is_derived"], false);

    // Open s1 (a.bin), s2 (b.bin), and derived s3 with SlotOrigin
    server.engine.open_slot_with_options(&fa, None, Some(hexing_unit::backing::BackingMode::PagedPread), None, true).unwrap();
    server.engine.open_slot_with_options(&fb, None, None, None, false).unwrap();
    let s3 = server
        .engine
        .open_derived_slot(
            "inflated",
            std::sync::Arc::new(b"DERIVED_PAYLOAD".to_vec()),
            hexing_unit::slots::SlotOrigin {
                source_slot: Some(hexing_unit::slots::SlotId(1)),
                source_range: Some(hexing_unit::backing::ByteRange { start: 0, end: Some(15) }),
                producer: "plugin.gzip".to_string(),
            },
            false,
        )
        .unwrap()
        .slot_id;

    // file_info for derived slot includes origin provenance
    let d_info = server.process_request(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "file_info", "arguments": { "slot_id": s3.to_string() } }
    }));
    let d_sc = &d_info[0]["result"]["structuredContent"];
    assert_eq!(d_sc["is_derived"], true);
    assert_eq!(d_sc["origin"]["producer"], "plugin.gzip");
    assert_eq!(d_sc["origin"]["source_slot"], "s1");

    // compare_slots validation rejects missing slot_b, max_diffs=0, preview_bytes>64, unknown slot
    for (bad_id, bad_args) in [
        (4, serde_json::json!({ "slot_a": "s1" })),
        (5, serde_json::json!({ "slot_a": "s1", "slot_b": "s2", "max_diffs": 0 })),
        (6, serde_json::json!({ "slot_a": "s1", "slot_b": "s2", "preview_bytes": 65 })),
        (7, serde_json::json!({ "slot_a": "s1", "slot_b": "s999" })),
    ] {
        let resp = server.process_request(serde_json::json!({
            "jsonrpc": "2.0", "id": bad_id, "method": "tools/call",
            "params": { "name": "compare_slots", "arguments": bad_args }
        }));
        let is_err = resp[0].get("error").is_some()
            || resp[0]["result"]["isError"].as_bool() == Some(true);
        assert!(is_err, "Expected error for compare_slots case {}", bad_id);
    }

    // Bounded compare_slots splitting a run mid-way sets open_run_split=true & exact remaining_len
    let split = server.process_request(serde_json::json!({
        "jsonrpc": "2.0", "id": 8, "method": "tools/call",
        "params": {
            "name": "compare_slots",
            "arguments": {
                "slot_a": "s1", "slot_b": "s2",
                "offset_a": 0, "len_a": 80,
                "offset_b": 0, "len_b": 80,
                "max_scan_bytes": 35
            }
        }
    }));
    let s_sc = &split[0]["result"]["structuredContent"];
    assert_eq!(s_sc["done"], false);
    assert_eq!(s_sc["open_run_split"], true);
    assert_eq!(s_sc["remaining_len_a"], 45);
    assert_eq!(s_sc["remaining_len_b"], 45);

    // External file growth (100 -> 500 bytes) + backward search omitting start_offset with end_offset=200
    let mut grown = vec![0x11u8; 500];
    grown[350..355].copy_from_slice(b"HELLO");
    std::fs::write(&fa, &grown).unwrap();
    let bwd = server.process_request(serde_json::json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {
            "name": "search",
            "arguments": {
                "slot_id": "s1",
                "query": "HELLO",
                "mode": "text",
                "direction": "backward",
                "end_offset": 200
            }
        }
    }));
    let bwd_sc = &bwd[0]["result"]["structuredContent"];
    assert_eq!(bwd_sc["match_count"], 1);
    assert_eq!(bwd_sc["matches"][0]["offset"], 350);

    a[0] = 0;
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn test_phase4b_mcp_fluency_tools_read_bytes_workspace_atomic_view_and_search_options() {
    let base = create_temp_dir("hexing_mcp_phase4b_fluency");
    let ws = base.join("ws");
    let sub = ws.join("nested");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(ws.join(".gitignore"), "ignored.bin\n").unwrap();
    create_temp_test_file(&ws, "ignored.bin", b"SECRET");
    create_temp_test_file(&ws, ".hidden.bin", b"HIDDEN");
    create_temp_test_file(&sub, "payload.bin", b"Hello [world]\\c! \x00\x7fELF_END");

    let mcp_cfg = hexing_unit::app_config::McpConfig {
        max_read_bytes: 32,
        default_read_bytes: 16,
        ..hexing_unit::app_config::McpConfig::default()
    };
    let engine = FileEngine::new(ws.clone(), 16384);
    let mut server = McpServer::with_config(engine, PluginManager::new(), mcp_cfg);

    // 1. Dynamic initialize.instructions reflects workspace and configured limits
    let init = server.process_request(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": MCP_PROTOCOL_VERSION_STRUCTURED }
    }));
    let instr = init[0]["result"]["instructions"].as_str().unwrap();
    assert!(instr.contains("max_read_bytes=32"));
    assert!(instr.contains(&ws.display().to_string()));

    // 2. list_workspace_files honors .gitignore and hidden filter, decodes as Pure-TOON v4.4
    let listed = server
        .handle_tool_call("list_workspace_files", serde_json::json!({ "sniff_binary": true }))
        .unwrap();
    assert!(listed.get("structuredContent").is_none());
    let listed_dec: serde_json::Value =
        toon_format::decode_default(listed["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed_dec["count"], 1);
    assert_eq!(listed_dec["files"][0]["path"], "nested/payload.bin");
    assert_eq!(listed_dec["files"][0]["is_binary"], true);

    // Workspace escape rejected cleanly
    assert!(server
        .handle_tool_call("list_workspace_files", serde_json::json!({ "path": ".." }))
        .is_err());

    // 3. open_file with invalid view_id fails BEFORE opening slot; valid view_id switches atomically
    assert!(server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "nested/payload.bin", "view_id": "no.such.view" })
        )
        .is_err());
    assert_eq!(server.engine.slots.len(), 0);

    let opened = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": "nested/payload.bin", "view_id": "core.plain_text" }),
        )
        .unwrap();
    let opened_dec: serde_json::Value =
        toon_format::decode_default(opened["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(opened_dec["view_id"], "core.plain_text");
    assert_eq!(opened_dec["active_view"], "core.plain_text");

    // 4. slot_info returns canonical Pure-TOON metadata matching file_info
    let sinfo = server
        .handle_tool_call("slot_info", serde_json::json!({ "slot_id": "s1" }))
        .unwrap();
    let sinfo_dec: serde_json::Value =
        toon_format::decode_default(sinfo["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sinfo_dec["slot_id"], "s1");
    assert_eq!(sinfo_dec["view_id"], "core.plain_text");
    assert_eq!(sinfo_dec["file_open"], true);

    // 5. read_bytes supports 0xHEX offset/size strings and enforces max_read_bytes
    let rb = server
        .handle_tool_call(
            "read_bytes",
            serde_json::json!({ "slot_id": "s1", "offset": "0x0", "length": "0x10" }),
        )
        .unwrap();
    let rb_dec: serde_json::Value =
        toon_format::decode_default(rb["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rb_dec["length"], 16);
    assert_eq!(rb_dec["ascii"], "Hello [world]\\c!");
    assert_eq!(rb_dec["eof"], false);

    assert!(server
        .handle_tool_call("read_bytes", serde_json::json!({ "length": 64 }))
        .is_err());

    // 6. search literal=true preserves regex metachars and literal \c; case_insensitive works; hex+literal rejected
    let lit = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "[world]\\c",
                "mode": "text",
                "literal": true,
                "case_insensitive": false
            }),
        )
        .unwrap();
    let lit_dec: serde_json::Value =
        toon_format::decode_default(lit["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(lit_dec["match_count"], 1);
    assert_eq!(lit_dec["matches"][0]["offset"], 6);

    let ci = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "HELLO [WORLD]",
                "mode": "text",
                "literal": true,
                "case_insensitive": true
            }),
        )
        .unwrap();
    let ci_dec: serde_json::Value =
        toon_format::decode_default(ci["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ci_dec["match_count"], 1);
    assert_eq!(ci_dec["matches"][0]["offset"], 0);

    assert!(server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "7f 45", "mode": "hex", "literal": true })
        )
        .is_err());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_mcp_remediation_git_guard_query_budget_config_defaults_and_atomic_open_rollback() {
    let base = std::env::temp_dir().join(format!("hexing_mcp_remed_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join(".git")).unwrap();
    std::fs::write(base.join(".git/config"), b"[core]\n").unwrap();
    std::fs::write(base.join("aaa.bin"), b"MATCH_1 MATCH_2 MATCH_3").unwrap();
    std::fs::write(base.join("bbb.bin"), b"MATCH_1 MATCH_2 MATCH_3").unwrap();
    std::fs::write(base.join("zzz_needle.bin"), b"needle").unwrap();

    let mcp_cfg = hexing_unit::app_config::McpConfig {
        default_search_max_matches: 1,
        default_diff_max_diffs: 1,
        default_viewport_cols: 8,
        default_viewport_rows: 2,
        ..Default::default()
    };

    let mut engine = FileEngine::new(base.clone(), 4096);
    engine.open_file(base.join("aaa.bin")).unwrap();
    let mut server = McpServer::with_config(engine, PluginManager::new(), mcp_cfg);

    // 1. list_workspace_files MUST refuse direct .git subpath even with include_hidden=true
    let git_res = server.handle_tool_call(
        "list_workspace_files",
        serde_json::json!({ "path": ".git", "include_hidden": true }),
    );
    assert!(git_res.is_err());

    // 2. list_workspace_files with query + small max_entries=1 still finds zzz_needle.bin
    let q_res = server
        .handle_tool_call(
            "list_workspace_files",
            serde_json::json!({ "query": "zzz_needle", "max_entries": 1 }),
        )
        .unwrap();
    let q_dec: serde_json::Value =
        toon_format::decode_default(q_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(q_dec["count"], 1);
    assert_eq!(q_dec["files"][0]["path"], "zzz_needle.bin");

    // 3. Configured default_search_max_matches=1 is honored when max_matches is omitted
    let s_res = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "MATCH_", "mode": "text" }),
        )
        .unwrap();
    let s_dec: serde_json::Value =
        toon_format::decode_default(s_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(s_dec["match_count"], 1);
    assert_eq!(s_dec["done"], false);

    // 4. open_file with unknown view_id must fail without leaking a slot or changing focus
    let before_slots = server.engine.slots.len();
    let before_focus = server.engine.slots.focus_id();
    let bad_open = server.handle_tool_call(
        "open_file",
        serde_json::json!({ "path": "bbb.bin", "view_id": "nonexistent.plugin" }),
    );
    assert!(bad_open.is_err());
    assert_eq!(server.engine.slots.len(), before_slots);
    assert_eq!(server.engine.slots.focus_id(), before_focus);

    let _ = std::fs::remove_dir_all(&base);
}


#[test]
fn test_mcp_hex_and_unit_string_offsets_accepted_uniformly() {
    let base = create_temp_dir("mcp_uniform_hex_offsets");
    let f1 = base.join("a.bin");
    let f2 = base.join("b.bin");
    let mut buf1 = vec![0x11u8; 8192];
    let mut buf2 = vec![0x11u8; 8192];
    buf1[0x100..0x104].copy_from_slice(b"MARK");
    buf2[0x100..0x104].copy_from_slice(b"DIFF");
    std::fs::write(&f1, &buf1).unwrap();
    std::fs::write(&f2, &buf2).unwrap();

    let engine = FileEngine::new(base.clone(), 65536);
    let mut server = McpServer::new(engine, PluginManager::new());

    let open1 = server
        .handle_tool_call("open_file", serde_json::json!({ "path": "a.bin", "offset": "0x80" }))
        .unwrap();
    let d1: serde_json::Value =
        toon_format::decode_default(open1["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d1["cursor_offset"], 0x80);

    let _ = server
        .handle_tool_call("open_file", serde_json::json!({ "path": "b.bin", "offset": "1KiB", "focus": false }))
        .unwrap();

    let nav = server
        .handle_tool_call("navigate_offset", serde_json::json!({ "offset": "0x100" }))
        .unwrap();
    let d_nav: serde_json::Value =
        toon_format::decode_default(nav["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d_nav["cursor_offset"], 0x100);

    let pin = server
        .handle_tool_call("pin_region", serde_json::json!({ "offset": "0x100", "len": "1KiB" }))
        .unwrap();
    let d_pin: serde_json::Value =
        toon_format::decode_default(pin["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d_pin["offset"], 0x100);
    assert_eq!(d_pin["len"], 1024);

    let srch = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "MARK",
                "mode": "text",
                "literal": true,
                "start_offset": "0x80",
                "end_offset": "0x200"
            }),
        )
        .unwrap();
    let d_srch: serde_json::Value =
        toon_format::decode_default(srch["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d_srch["match_count"], 1);
    assert_eq!(d_srch["matches"][0]["offset"], 0x100);

    let cmp = server
        .handle_tool_call(
            "compare_slots",
            serde_json::json!({
                "slot_a": "s1",
                "slot_b": "s2",
                "offset_a": "0x100",
                "offset_b": "0x100",
                "len_a": "0x100",
                "len_b": "0x100"
            }),
        )
        .unwrap();
    let d_cmp: serde_json::Value =
        toon_format::decode_default(cmp["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(d_cmp["equal"], false);
    assert_eq!(d_cmp["diffs"][0]["offset_a"], 0x100);
    assert_eq!(d_cmp["diffs"][0]["length"], 4);

    let _ = std::fs::remove_dir_all(&base);
}
