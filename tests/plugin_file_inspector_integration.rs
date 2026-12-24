//! End-to-end integration tests for the real compiled `libhexing_plugin_file_inspector.so`
//! dynamic C-ABI plugin across `PluginManager`, `PluginTransformer`, `ViewportLayout`
//! non-collapsed 3-pane widths, JSON Schema validation, and Pure-TOON MCP dispatch.

use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use hexing_unit::engine::FileEngine;
use hexing_unit::mcp::McpServer;
use hexing_unit::plugin::PluginManager;
use hexing_unit::plugin_tools::{
    PluginSlicePolicy, PluginToolArgs, resolve_plugin_slice_bounds, validate_plugin_tool_args,
};

static BUILD_SO_ONCE: Once = Once::new();
static NEXT_TEST_DIR_ID: AtomicUsize = AtomicUsize::new(0);

fn ensure_file_inspector_so_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let debug_dir = manifest_dir.join("target").join("debug");
    let so_name = if cfg!(target_os = "macos") {
        "libhexing_plugin_file_inspector.dylib"
    } else if cfg!(target_os = "windows") {
        "hexing_plugin_file_inspector.dll"
    } else {
        "libhexing_plugin_file_inspector.so"
    };
    let so_path = debug_dir.join(so_name);

    BUILD_SO_ONCE.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "hexing-plugin-file-inspector"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build hexing-plugin-file-inspector cdylib");
        assert!(
            status.success(),
            "cargo build -p hexing-plugin-file-inspector failed"
        );
    });
    assert!(so_path.exists(), "compiled plugin not found at {:?}", so_path);

    let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let isolated = std::env::temp_dir().join(format!(
        "hexing_file_inspector_so_test_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = std::fs::remove_dir_all(&isolated);
    std::fs::create_dir_all(&isolated).unwrap();
    std::fs::copy(&so_path, isolated.join(so_name)).unwrap();
    isolated
}

fn create_fixture_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(bytes).unwrap();
    path
}

fn build_synthetic_re_fixture() -> Vec<u8> {
    let mut buf = vec![0u8; 8192];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    buf[0x80..0x84].copy_from_slice(b"PE\0\0");
    buf[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
    buf[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes());
    buf[0x96..0x98].copy_from_slice(&0x0022u16.to_le_bytes());
    buf[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
    buf[0xA8..0xAC].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[0xB0..0xB8].copy_from_slice(&0x0001_4000_0000_u64.to_le_bytes());
    buf[0xD4..0xD8].copy_from_slice(&0x200u32.to_le_bytes());
    buf[0xDE..0xE0].copy_from_slice(&0x0140u16.to_le_bytes());
    let s0 = 0x188;
    buf[s0..s0 + 5].copy_from_slice(b".text");
    buf[s0 + 8..s0 + 12].copy_from_slice(&0x1800u32.to_le_bytes());
    buf[s0 + 12..s0 + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[s0 + 16..s0 + 20].copy_from_slice(&0x1800u32.to_le_bytes());
    buf[s0 + 20..s0 + 24].copy_from_slice(&0x200u32.to_le_bytes());
    buf[s0 + 36..s0 + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());

    buf[0x800..0x810].copy_from_slice(&[
        0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5, 0x30, 0x01, 0x67, 0x2B, 0xFE, 0xD7, 0xAB,
        0x76,
    ]);
    let mut pos = 0x900;
    for &b in b"WidePayloadMarker" {
        buf[pos] = b;
        buf[pos + 1] = 0;
        pos += 2;
    }
    for (idx, slot) in buf[0x1000..0x1400].iter_mut().enumerate() {
        *slot = (idx & 0xFF) as u8;
    }
    buf
}

fn run_mcp_session(server: &mut McpServer, requests: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let input = requests
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let reader = BufReader::new(Cursor::new(input.into_bytes()));
    let mut out = Vec::new();
    server.run_stdio(reader, &mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|v| v.get("id").is_some())
        .collect()
}

#[test]
fn test_real_so_plugin_loading_pane_widths_and_schema_validation() {
    let plugin_dir = ensure_file_inspector_so_dir();
    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);

    let specs = pm.all_plugin_tool_specs();
    assert_eq!(specs.len(), 5, "expected 5 tools from plugin.file_inspector");
    for spec in &specs {
        assert_eq!(spec.plugin_id, "plugin.file_inspector");
        assert_eq!(spec.slice_policy, PluginSlicePolicy::FileHead);
        assert!(spec.mcp_input_schema.get("slice_policy").is_none());
        assert!(spec.mcp_input_schema.get("human_hint").is_none());
        assert!(spec.mcp_input_schema.get("agent_hint").is_none());
    }

    let mut transformer = pm.create_transformer("plugin.file_inspector").unwrap();
    let widths = transformer.pane_widths_for_width(1024, 120);
    assert_eq!(widths.len(), 3);
    assert_eq!(widths[0], 12);
    assert_eq!(widths[1], 18);
    assert!(widths[2] >= 40, "proportional detail pane collapsed: {:?}", widths);

    // Narrow terminal (25 cols) must NEVER starve proportional Detail pane to 0!
    let narrow = transformer.pane_widths_for_width(1024, 25);
    assert_eq!(narrow.len(), 3);
    assert!(narrow[2] >= 1, "narrow terminal starved detail pane: {:?}", narrow);
    assert!(narrow.iter().sum::<usize>() <= 25);

    // Zero-width terminal must never panic
    let zero = transformer.pane_widths_for_width(1024, 0);
    assert_eq!(zero, vec![0, 0, 0]);

    // Host slice bounds SSOT: default 64 KiB grants 1 MiB FileHead; explicitly lowered cap (<64 KiB) is honored!
    assert_eq!(
        resolve_plugin_slice_bounds(64 * 1024, PluginSlicePolicy::FileHead),
        (1024 * 1024, 1024 * 1024)
    );
    assert_eq!(
        resolve_plugin_slice_bounds(16 * 1024, PluginSlicePolicy::FileHead),
        (16 * 1024, 16 * 1024)
    );
    assert_eq!(
        resolve_plugin_slice_bounds(4 * 1024 * 1024, PluginSlicePolicy::FileHead),
        (1024 * 1024, 4 * 1024 * 1024)
    );

    let fixture = build_synthetic_re_fixture();
    transformer.transform(&fixture, 1024, 0, 0, &[], None).unwrap();
    assert!(transformer.line_count() >= 5);
    assert_eq!(transformer.get_pane_line(0, 0), Some("Format"));
    assert!(transformer.get_pane_line(2, 0).unwrap().contains("PE/COFF"));
    assert!(transformer.get_agent_representation().contains("rows["));

    let va_spec = specs.iter().find(|s| s.tool_name == "va_to_offset").unwrap();
    let ok_hex = PluginToolArgs::from_json_object_str(r#"{"va":"0x140001000"}"#).unwrap();
    let ok_int = PluginToolArgs::from_json_object_str(r#"{"va":4096}"#).unwrap();
    let bad_neg = PluginToolArgs::from_json_object_str(r#"{"va":-1}"#).unwrap();
    let bad_bool = PluginToolArgs::from_json_object_str(r#"{"va":true}"#).unwrap();
    assert!(validate_plugin_tool_args(va_spec, &ok_hex).is_ok());
    assert!(validate_plugin_tool_args(va_spec, &ok_int).is_ok());
    assert!(validate_plugin_tool_args(va_spec, &bad_neg).is_err());
    assert!(validate_plugin_tool_args(va_spec, &bad_bool).is_err());

    let str_spec = specs.iter().find(|s| s.tool_name == "strings").unwrap();
    let ok_enc = PluginToolArgs::from_json_object_str(r#"{"encoding":"utf16le","min_len":4}"#).unwrap();
    let bad_enc = PluginToolArgs::from_json_object_str(r#"{"encoding":"ebcdic"}"#).unwrap();
    let bad_min = PluginToolArgs::from_json_object_str(r#"{"min_len":1}"#).unwrap();
    assert!(validate_plugin_tool_args(str_spec, &ok_enc).is_ok());
    assert!(validate_plugin_tool_args(str_spec, &bad_enc).is_err());
    assert!(validate_plugin_tool_args(str_spec, &bad_min).is_err());

    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_real_so_mcp_file_head_dispatch_and_pure_toon_roundtrip() {
    let plugin_dir = ensure_file_inspector_so_dir();
    let fixture_bytes = build_synthetic_re_fixture();
    let fixture_path = create_fixture_file(&plugin_dir, "sample.exe", &fixture_bytes);

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let mut server = McpServer::new(FileEngine::new(plugin_dir.clone(), 4), pm);

    let requests = vec![
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"} }
        }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "open_file", "arguments": { "path": fixture_path.to_str().unwrap() } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "plugin_file_inspector__inspect", "arguments": {} }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "plugin_file_inspector__entropy", "arguments": {} }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "plugin_file_inspector__strings", "arguments": { "encoding": "utf16le", "filter": "WidePayload" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "plugin_file_inspector__va_to_offset", "arguments": { "va": "0x140001600" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": { "name": "set_view_mode", "arguments": { "view_id": "plugin.file_inspector" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": "read_viewport", "arguments": {} }
        }),
    ];

    let responses = run_mcp_session(&mut server, &requests);
    assert_eq!(responses.len(), 9);

    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "plugin_file_inspector__inspect",
        "plugin_file_inspector__sections",
        "plugin_file_inspector__va_to_offset",
        "plugin_file_inspector__entropy",
        "plugin_file_inspector__strings",
    ] {
        assert!(names.contains(&expected), "missing MCP tool {}", expected);
    }

    for (idx, resp) in responses.iter().enumerate().skip(3) {
        assert!(
            !resp["result"]["isError"].as_bool().unwrap_or(false),
            "MCP call {} returned error: {:?}",
            idx + 1,
            resp
        );
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let decoded = toon_format::decode_default::<serde_json::Value>(text);
        assert!(
            decoded.is_ok(),
            "MCP call {} output is not valid Pure-TOON:\n{}\nErr: {:?}",
            idx + 1,
            text,
            decoded.err()
        );
    }

    let inspect_text = responses[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(inspect_text.contains("PE/COFF"), "inspect: {}", inspect_text);
    assert!(inspect_text.contains("AES_SBOX"), "FileHead missed AES_SBOX at 0x800: {}", inspect_text);

    let entropy_text = responses[4]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(entropy_text.contains("0x800"), "entropy missed AES_SBOX offset: {}", entropy_text);
    assert!(entropy_text.contains("0x1000"), "entropy missed high-entropy anomaly at 0x1000: {}", entropy_text);

    let strings_text = responses[5]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(strings_text.contains("WidePayloadMarker"), "strings missed UTF-16LE at 0x900: {}", strings_text);

    let va_text = responses[6]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(va_text.contains("0x800"), "va_to_offset wrong mapping: {}", va_text);

    let viewport_text = responses[8]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(viewport_text.contains("plugin.file_inspector"), "viewport: {}", viewport_text);

    let _ = std::fs::remove_dir_all(&plugin_dir);
}
