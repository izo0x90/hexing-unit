//! End-to-end integration tests for the real compiled `libhexing_plugin_struct_lens.so`
//! dynamic C-ABI plugin across `PluginManager`, 5-pane `ViewportLayout` widths, CLI `--arg`/
//! `--args-json`/`dump --view`, zero-file MCP `list_templates`/`validate_schema`, and full
//! agent-iterative custom schema hypothesis & refinement in Pure-TOON.

use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use hexing_unit::backing::BackingConfig;
use hexing_unit::cli::{
    DumpArgs, OutputFormat, PluginToolArgs as CliPluginToolArgs, run_dump_command,
    run_plugin_tool_command,
};
use hexing_unit::engine::FileEngine;
use hexing_unit::mcp::McpServer;
use hexing_unit::plugin::PluginManager;
use hexing_unit::plugin_tools::{PluginSlicePolicy, PluginToolArgs, validate_plugin_tool_args};

static BUILD_SO_ONCE: Once = Once::new();
static NEXT_TEST_DIR_ID: AtomicUsize = AtomicUsize::new(0);

fn ensure_struct_lens_so_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let debug_dir = manifest_dir.join("target").join("debug");
    let so_name = if cfg!(target_os = "macos") {
        "libhexing_plugin_struct_lens.dylib"
    } else if cfg!(target_os = "windows") {
        "hexing_plugin_struct_lens.dll"
    } else {
        "libhexing_plugin_struct_lens.so"
    };
    let so_path = debug_dir.join(so_name);

    BUILD_SO_ONCE.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "hexing-plugin-struct-lens"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build hexing-plugin-struct-lens cdylib");
        assert!(
            status.success(),
            "cargo build -p hexing-plugin-struct-lens failed"
        );
    });
    assert!(so_path.exists(), "compiled plugin not found at {:?}", so_path);

    let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let isolated = std::env::temp_dir().join(format!(
        "hexing_struct_lens_so_test_{}_{}",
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

fn build_sqlite_fixture() -> Vec<u8> {
    let mut buf = vec![0u8; 256];
    buf[0..16].copy_from_slice(b"SQLite format 3\0");
    buf[16..18].copy_from_slice(&4096u16.to_be_bytes());
    buf[18] = 2;
    buf[19] = 2;
    buf[21] = 64;
    buf[22] = 32;
    buf[23] = 32;
    buf[56..60].copy_from_slice(&1u32.to_be_bytes());
    buf[96..100].copy_from_slice(&3_045_001u32.to_be_bytes());
    buf
}

/// Custom unknown binary protocol fixture for the agent iterative hypothesis loop:
/// - offset 0..4:   magic "HX01"
/// - offset 4..6:   flags u16le = 0x0005 (COMPRESSED | SIGNED)
/// - offset 6..8:   item_count u16le = 2
/// - offset 8..10:  item[0] u16le = 0x1122
/// - offset 10..12: item[1] u16le = 0x3344
/// - offset 12..16: tag_len u32le = 4 ("TEST")
fn build_custom_protocol_fixture() -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"HX01");
    buf.extend_from_slice(&0x0005u16.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&0x1122u16.to_le_bytes());
    buf.extend_from_slice(&0x3344u16.to_le_bytes());
    buf.extend_from_slice(&4u32.to_le_bytes());
    buf.extend_from_slice(b"TEST");
    buf.extend_from_slice(b"TAIL!");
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
fn test_real_so_loading_five_pane_widths_and_schema_validation() {
    let plugin_dir = ensure_struct_lens_so_dir();
    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);

    let specs = pm.all_plugin_tool_specs();
    assert_eq!(specs.len(), 3, "expected 3 tools from plugin.struct_lens");
    for spec in &specs {
        assert_eq!(spec.plugin_id, "plugin.struct_lens");
        assert!(spec.mcp_input_schema.get("slice_policy").is_none());
        assert!(spec.mcp_input_schema.get("human_hint").is_none());
        assert!(spec.mcp_input_schema.get("agent_hint").is_none());
        let expected_policy = match spec.tool_name.as_str() {
            "list_templates" => PluginSlicePolicy::Viewport,
            "validate_schema" => PluginSlicePolicy::None,
            "apply_schema" => PluginSlicePolicy::CursorSlice,
            other => panic!("unexpected tool {}", other),
        };
        assert_eq!(spec.slice_policy, expected_policy);
    }

    // 5-pane layout widths must NEVER starve any pane across 120, 80, 70, 40 cols; 0 -> all 0
    let transformer = pm.create_transformer("plugin.struct_lens").unwrap();
    for term_w in [120usize, 80, 70, 40] {
        let widths = transformer.pane_widths_for_width(64, term_w);
        assert_eq!(widths.len(), 5, "expected 5 panes at width {}", term_w);
        for (idx, &w) in widths.iter().enumerate() {
            assert!(
                w >= 2,
                "pane {} starved at term_w={}: {:?}",
                idx,
                term_w,
                widths
            );
        }
    }
    assert_eq!(transformer.pane_widths_for_width(64, 0), vec![0, 0, 0, 0, 0]);

    // Host JSON schema validator accepts both object and string `schema` and endian aliases
    let apply_spec = specs.iter().find(|s| s.tool_name == "apply_schema").unwrap();
    let obj_args = PluginToolArgs::from_json_object_str(
        r#"{"schema":{"name":"p","fields":[{"name":"a","type":"u8"}]},"endian":"little"}"#,
    )
    .unwrap();
    assert!(validate_plugin_tool_args(apply_spec, &obj_args).is_ok());

    let str_args = PluginToolArgs::from_json_object_str(
        r#"{"schema":"name = 'p'\n[[fields]]\nname = 'a'\ntype = 'u8'","endian":"big"}"#,
    )
    .unwrap();
    assert!(validate_plugin_tool_args(apply_spec, &str_args).is_ok());

    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_cli_templates_inline_toml_and_dump_view() {
    let plugin_dir = ensure_struct_lens_so_dir();
    let work_dir = std::env::temp_dir().join(format!(
        "hexing_struct_lens_cli_work_{}_{}",
        std::process::id(),
        NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let db_path = create_fixture_file(&work_dir, "sample.db", &build_sqlite_fixture());
    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let backing_cfg = BackingConfig::default();

    // 1. CLI `apply_schema` with `--arg template=sqlite_header` in JSON
    let cli_args = CliPluginToolArgs {
        plugin_or_view: "plugin.struct_lens".to_string(),
        tool: "apply_schema".to_string(),
        file: Some(db_path.clone()),
        offset: Some("0".to_string()),
        length: None,
        args: vec!["template=sqlite_header".to_string()],
        args_json: None,
        format: OutputFormat::Json,
    };
    let mut out = Vec::new();
    run_plugin_tool_command(&cli_args, &backing_cfg, &pm, 64 * 1024, &mut out).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["schema_name"], "sqlite_header");
    assert_eq!(parsed["bytes_consumed"], 100);
    assert_eq!(parsed["valid_assertions"], 4);
    assert_eq!(parsed["failed_assertions"], 0);

    // 2. CLI `dump --view plugin.struct_lens --format toon` auto-detects sqlite_header
    let dump_args = DumpArgs {
        file: db_path,
        offset: "0".to_string(),
        length: Some("128".to_string()),
        width: 64,
        view: "plugin.struct_lens".to_string(),
        format: OutputFormat::Toon,
    };
    let mut dump_out = Vec::new();
    run_dump_command(&dump_args, &backing_cfg, &pm, 64 * 1024, &mut dump_out).unwrap();
    let dump_str = String::from_utf8(dump_out).unwrap();
    assert!(dump_str.contains("plugin: plugin.struct_lens"));
    assert!(dump_str.contains("template: sqlite_header"));
    let decoded: serde_json::Value = toon_format::decode_default(&dump_str)
        .unwrap_or_else(|e| panic!("CLI dump Pure-TOON invalid: {}\n{}", e, dump_str));
    assert_eq!(decoded["view"], "plugin.struct_lens");
    let inner_toon = decoded["output"].as_str().expect("CLI dump TOON must contain output field");
    let inner_decoded: serde_json::Value = toon_format::decode_default(inner_toon)
        .unwrap_or_else(|e| panic!("Inner plugin Pure-TOON invalid: {}\n{}", e, inner_toon));
    assert_eq!(inner_decoded["template"], "sqlite_header");

    // 3. CLI `apply_schema` with `--args-json` passing inline TOML schema + big endian override
    let toml_args = CliPluginToolArgs {
        plugin_or_view: "plugin.struct_lens".to_string(),
        tool: "apply_schema".to_string(),
        file: Some(work_dir.join("sample.db")),
        offset: Some("0x10".to_string()),
        length: Some("8".to_string()),
        args: vec![],
        args_json: Some(
            serde_json::json!({
                "schema": "name = 'hdr_slice'\n[[fields]]\nname = 'page_size'\ntype = 'u16'\n[[fields]]\nname = 'write_ver'\ntype = 'u8'\n",
                "endian": "big"
            })
            .to_string(),
        ),
        format: OutputFormat::Json,
    };
    let mut toml_out = Vec::new();
    run_plugin_tool_command(&toml_args, &backing_cfg, &pm, 64 * 1024, &mut toml_out).unwrap();
    let toml_parsed: serde_json::Value = serde_json::from_slice(&toml_out).unwrap();
    assert_eq!(toml_parsed["schema_name"], "hdr_slice");
    assert_eq!(toml_parsed["slice_offset"], "0x10");
    assert_eq!(toml_parsed["fields"][0]["value"], "4096");
    assert_eq!(toml_parsed["fields"][1]["value"], "2");

    let _ = std::fs::remove_dir_all(&work_dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_mcp_zero_file_and_agent_iterative_schema_refinement_loop() {
    let plugin_dir = ensure_struct_lens_so_dir();
    let work_dir = std::env::temp_dir().join(format!(
        "hexing_struct_lens_mcp_work_{}_{}",
        std::process::id(),
        NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let custom_path = create_fixture_file(&work_dir, "proto.bin", &build_custom_protocol_fixture());
    let db_path = create_fixture_file(&work_dir, "sample.db", &build_sqlite_fixture());

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let engine = FileEngine::new(work_dir.clone(), 4);
    let mut server = McpServer::new(engine, pm);

    // Hypothesis v1: agent guesses magic="HX02" (mismatch!) and doesn't yet parse trailing tag
    let hypothesis_v1 = serde_json::json!({
        "name": "proto_v1",
        "endian": "le",
        "fields": [
            { "name": "magic", "type": "ascii", "count": 4, "expect": "HX02" },
            { "name": "flags", "type": "u16", "display": "hex" },
            { "name": "item_count", "type": "u16" }
        ]
    });

    // Hypothesis v2: refined with bitflags, dynamic count_field array, conditional tag!
    let hypothesis_v2 = serde_json::json!({
        "name": "proto_v2",
        "endian": "le",
        "bitflags": {
            "ProtoFlags": { "0x0001": "COMPRESSED", "0x0004": "SIGNED" }
        },
        "fields": [
            { "name": "magic", "type": "ascii", "count": 4, "expect": "HX01" },
            { "name": "flags", "type": "u16", "flags_ref": "ProtoFlags" },
            { "name": "item_count", "type": "u16" },
            { "name": "items", "type": "array", "element_type": "u16", "count_field": "item_count", "display": "hex" },
            { "name": "tag_len", "type": "u32", "when": { "field": "flags", "op": "bit_set", "value": "0x0004" } },
            { "name": "tag", "type": "ascii", "count_field": "tag_len", "when": { "field": "flags", "op": "bit_set", "value": "0x0004" }, "expect": "TEST" }
        ]
    });

    let requests = vec![
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        // Zero-file MCP calls: list_templates & validate_schema MUST succeed before open_file!
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plugin_struct_lens__list_templates","arguments":{}}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"plugin_struct_lens__validate_schema","arguments":{"schema": hypothesis_v2}}}),
        // Open custom protocol file
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"open_file","arguments":{"path": custom_path.to_string_lossy()}}}),
        // Step 1 of agent loop: apply hypothesis v1 -> catches mismatch + reveals tail_preview!
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"plugin_struct_lens__apply_schema","arguments":{"schema": hypothesis_v1}}}),
        // Step 2 of agent loop: apply refined hypothesis v2 -> 100% assertion pass + tail "TAIL!"
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"plugin_struct_lens__apply_schema","arguments":{"schema": hypothesis_v2}}}),
        // Open SQLite file, switch view to plugin.struct_lens, read 5-pane Pure-TOON viewport
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"open_file","arguments":{"path": db_path.to_string_lossy()}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"plugin.struct_lens"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"read_viewport","arguments":{}}}),
    ];

    let responses = run_mcp_session(&mut server, &requests);
    let by_id = |id: u64| -> &serde_json::Value {
        responses
            .iter()
            .find(|r| r["id"].as_u64() == Some(id))
            .unwrap_or_else(|| panic!("missing response id {}", id))
    };

    for id in [2u64, 3, 5, 6, 9] {
        let resp = by_id(id);
        assert!(resp["result"]["isError"] != true, "MCP call {} failed: {:?}", id, resp);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let decoded: serde_json::Value = toon_format::decode_default(text)
            .unwrap_or_else(|e| panic!("MCP call {} not valid Pure-TOON: {}\n{}", id, e, text));
        match id {
            2 => {
                assert_eq!(decoded["template_count"], 8);
                assert_eq!(decoded["slice_len"], 0);
            }
            3 => {
                assert_eq!(decoded["valid"], true);
                assert_eq!(decoded["schema_name"], "proto_v2");
            }
            5 => {
                assert_eq!(decoded["failed_assertions"], 1);
                assert_eq!(decoded["bytes_consumed"], 8);
                assert_eq!(decoded["bytes_remaining"], 17);
                assert_eq!(decoded["next_offset"], "0x8");
            }
            6 => {
                assert_eq!(decoded["valid_assertions"], 2);
                assert_eq!(decoded["failed_assertions"], 0);
                assert_eq!(decoded["bytes_consumed"], 20);
                assert_eq!(decoded["bytes_remaining"], 5);
                assert_eq!(decoded["tail_preview_ascii"], "TAIL!");
                assert_eq!(decoded["fields"][1]["value"], "0x0005 (COMPRESSED | SIGNED)");
                assert_eq!(decoded["fields"][4]["value"], "0x3344");
                assert_eq!(decoded["fields"][6]["value"], "TEST");
            }
            9 => {
                assert!(text.contains("plugin: plugin.struct_lens"));
                assert!(text.contains("template: sqlite_header"));
                assert!(text.contains("\t]{field\toffset\ttype\traw\tvalue}:"));
            }
            _ => {}
        }
    }

    let _ = std::fs::remove_dir_all(&work_dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}
