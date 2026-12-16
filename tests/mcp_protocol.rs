use std::ffi::c_void;
use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hexing_unit::abi::{
    FFIMatchRange, FFIPluginManifest, FFIPluginVTable, FFISlice, FFIStatus, HEXING_ABI_VERSION,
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

    // Before switching: 11 core tools, no plugin tool
    let tools_before = responses[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_before.len(), 11);
    assert!(!tools_before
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

    // tools/list after switching (idx 5) includes namespaced plugin tool
    let tools_after = responses[5]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_after.len(), 12);
    assert!(tools_after
        .iter()
        .any(|t| t["name"] == "com_acme_elf__decode_header"));

    // Invoking plugin tool (idx 6) receives REAL viewport bytes (\x7fELF) and cursor_offset (4)
    assert_eq!(responses[6]["id"], 6);
    let sc = &responses[6]["result"]["structuredContent"];
    assert_eq!(sc["tool"], "decode.header");
    assert_eq!(sc["cursor_offset"], 4);
    assert_eq!(sc["viewport_len"], 20);
    assert_eq!(sc["first_four_hex"], "7f454c46");

    // Switching back emits notification (idx 8) and removes plugin tool from tools/list (idx 9)
    assert_eq!(responses[8]["method"], "notifications/tools/list_changed");
    let tools_restored = responses[9]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_restored.len(), 11);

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

    // 11b. search without start_offset defaults to current cursor_offset (now 12, past 0xDEADBEEF at 7)
    let from_cursor = server
        .handle_tool_call("search", serde_json::json!({ "query": "DE AD BE EF", "mode": "hex" }))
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
