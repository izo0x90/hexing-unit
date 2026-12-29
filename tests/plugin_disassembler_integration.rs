//! End-to-end integration tests for the real compiled `libhexing_plugin_disassembler.so`
//! dynamic C-ABI plugin + host `PluginSlicePolicy::CursorSlice` parity across `PluginManager`,
//! 4-pane `ViewportLayout` widths, JSON Schema validation, CLI routing-key rejection,
//! unlinked HeapSnapshot survival, and Pure-TOON MCP dispatch.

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
use hexing_unit::plugin_tools::{
    PluginSlicePolicy, PluginToolArgs, resolve_plugin_slice_bounds, validate_plugin_tool_args,
};

static BUILD_SO_ONCE: Once = Once::new();
static NEXT_TEST_DIR_ID: AtomicUsize = AtomicUsize::new(0);

fn ensure_disassembler_so_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let debug_dir = manifest_dir.join("target").join("debug");
    let so_name = if cfg!(target_os = "macos") {
        "libhexing_plugin_disassembler.dylib"
    } else if cfg!(target_os = "windows") {
        "hexing_plugin_disassembler.dll"
    } else {
        "libhexing_plugin_disassembler.so"
    };
    let so_path = debug_dir.join(so_name);

    BUILD_SO_ONCE.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "hexing-plugin-disassembler"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build hexing-plugin-disassembler cdylib");
        assert!(
            status.success(),
            "cargo build -p hexing-plugin-disassembler failed"
        );
    });
    assert!(so_path.exists(), "compiled plugin not found at {:?}", so_path);

    let seq = NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let isolated = std::env::temp_dir().join(format!(
        "hexing_disassembler_so_test_{}_{}",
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

/// Builds a valid PE32+ x86_64 fixture with a `.text` section at file offset `0x200` (RVA `0x1000`),
/// placing 3 padding `int3` bytes at `0x200..0x203` and a recognizable x86_64 function starting at
/// unaligned file offset `0x203`.
fn build_pe64_code_fixture() -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    buf[0x80..0x84].copy_from_slice(b"PE\0\0");
    buf[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
    buf[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes());
    buf[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
    buf[0xA8..0xAC].copy_from_slice(&0x1003u32.to_le_bytes());
    buf[0xB0..0xB8].copy_from_slice(&0x0001_4000_0000_u64.to_le_bytes());
    let s0 = 0x188;
    buf[s0..s0 + 5].copy_from_slice(b".text");
    buf[s0 + 8..s0 + 12].copy_from_slice(&0x800u32.to_le_bytes());
    buf[s0 + 12..s0 + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[s0 + 16..s0 + 20].copy_from_slice(&0x800u32.to_le_bytes());
    buf[s0 + 20..s0 + 24].copy_from_slice(&0x200u32.to_le_bytes());
    buf[s0 + 36..s0 + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());

    buf[0x200..0x203].copy_from_slice(&[0xCC, 0xCC, 0xCC]);
    let func: &[u8] = &[
        0x55, // push rbp
        0x48, 0x89, 0xE5, // mov rbp, rsp
        0x48, 0x83, 0xEC, 0x10, // sub rsp, 0x10
        0x85, 0xC0, // test eax, eax
        0x75, 0x02, // jne +2
        0x5D, // pop rbp
        0xC3, // ret
        0x31, 0xC0, // xor eax, eax
        0x5D, // pop rbp
        0xC3, // ret
    ];
    buf[0x203..0x203 + func.len()].copy_from_slice(func);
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
fn test_real_so_loading_pane_widths_and_slice_bounds() {
    let plugin_dir = ensure_disassembler_so_dir();
    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);

    let specs = pm.all_plugin_tool_specs();
    assert_eq!(specs.len(), 4, "expected 4 tools from plugin.disassembler");
    for spec in &specs {
        assert_eq!(spec.plugin_id, "plugin.disassembler");
        assert!(spec.mcp_input_schema.get("slice_policy").is_none());
        assert!(spec.mcp_input_schema.get("human_hint").is_none());
        assert!(spec.mcp_input_schema.get("agent_hint").is_none());
        let expected_policy = match spec.tool_name.as_str() {
            "detect_arch" | "find_prologues" => PluginSlicePolicy::FileHead,
            "disasm_at" | "basic_blocks" => PluginSlicePolicy::CursorSlice,
            other => panic!("unexpected tool {}", other),
        };
        assert_eq!(spec.slice_policy, expected_policy);
    }

    // CursorSlice defaults to 64 KiB (capped by configured) and honors ceiling up to configured
    assert_eq!(
        resolve_plugin_slice_bounds(64 * 1024, PluginSlicePolicy::CursorSlice),
        (64 * 1024, 64 * 1024)
    );
    assert_eq!(
        resolve_plugin_slice_bounds(256 * 1024, PluginSlicePolicy::CursorSlice),
        (64 * 1024, 256 * 1024)
    );
    assert_eq!(
        resolve_plugin_slice_bounds(8 * 1024, PluginSlicePolicy::CursorSlice),
        (8 * 1024, 8 * 1024)
    );
    // FileHead honors explicit custom --max-read-bytes != 64 KiB
    assert_eq!(
        resolve_plugin_slice_bounds(64 * 1024, PluginSlicePolicy::FileHead),
        (1024 * 1024, 1024 * 1024)
    );
    assert_eq!(
        resolve_plugin_slice_bounds(32 * 1024, PluginSlicePolicy::FileHead),
        (32 * 1024, 32 * 1024)
    );

    // 4-pane layout widths must NEVER starve Operands across 120, 80, 70, 40, and 0 cols
    let transformer = pm.create_transformer("plugin.disassembler").unwrap();
    for term_w in [120usize, 80, 70, 40] {
        let widths = transformer.pane_widths_for_width(8, term_w);
        assert_eq!(widths.len(), 4, "expected 4 panes at width {}", term_w);
        assert!(
            widths[3] >= 8,
            "Operands pane starved at term_w={}: {:?}",
            term_w,
            widths
        );
    }
    let zero_w = transformer.pane_widths_for_width(8, 0);
    assert_eq!(zero_w, vec![0, 0, 0, 0]);

    // Schema validation accepts arch aliases + string/integer base_va
    let disasm_spec = specs.iter().find(|s| s.tool_name == "disasm_at").unwrap();
    let alias_args =
        PluginToolArgs::from_json_object_str(r#"{"arch":"amd64","base_va":"0x401000","count":16}"#)
            .unwrap();
    assert!(validate_plugin_tool_args(disasm_spec, &alias_args).is_ok());
    let int_va_args =
        PluginToolArgs::from_json_object_str(r#"{"arch":"rv64","base_va":4194304}"#).unwrap();
    assert!(validate_plugin_tool_args(disasm_spec, &int_va_args).is_ok());

    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_cli_rejects_routing_args_and_dump_honors_max_read_bytes() {
    let plugin_dir = ensure_disassembler_so_dir();
    let work_dir = std::env::temp_dir().join(format!(
        "hexing_disasm_cli_work_{}_{}",
        std::process::id(),
        NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();
    let pe_path = create_fixture_file(&work_dir, "sample.exe", &build_pe64_code_fixture());

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let backing_cfg = BackingConfig::default();

    // Passing `--arg offset=0x203` on CLI must be rejected with clear usage error (exit 2)
    let bad_cli_args = CliPluginToolArgs {
        plugin_or_view: "plugin.disassembler".to_string(),
        tool: "disasm_at".to_string(),
        file: Some(pe_path.clone()),
        offset: Some("0".to_string()),
        length: None,
        args: vec!["offset=0x203".to_string()],
        args_json: None,
        format: OutputFormat::Json,
    };
    let mut out = Vec::new();
    let err = run_plugin_tool_command(&bad_cli_args, &backing_cfg, &pm, 64 * 1024, &mut out)
        .expect_err("CLI --arg offset=... must be rejected");
    assert_eq!(err.exit_code, 2);
    assert!(err.message.contains("host routing option"));

    // `dump --view plugin.disassembler --length 2048` with configured max_read_bytes=1024 must fail
    let dump_args = DumpArgs {
        file: pe_path,
        offset: "0".to_string(),
        length: Some("2048".to_string()),
        width: 16,
        view: "plugin.disassembler".to_string(),
        format: OutputFormat::Toon,
    };
    let mut dump_out = Vec::new();
    let dump_err = run_dump_command(&dump_args, &backing_cfg, &pm, 1024, &mut dump_out)
        .expect_err("dump --view exceeding configured max_read_bytes ceiling must fail");
    assert_eq!(dump_err.exit_code, 2);
    assert!(dump_err.message.contains("exceeds ceiling"));

    let _ = std::fs::remove_dir_all(&work_dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_mcp_cursor_slice_parity_ambient_slot_unlinked_snapshot_and_pure_toon() {
    let plugin_dir = ensure_disassembler_so_dir();
    let work_dir = std::env::temp_dir().join(format!(
        "hexing_disasm_mcp_work_{}_{}",
        std::process::id(),
        NEXT_TEST_DIR_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let pe_path = create_fixture_file(&work_dir, "sample.exe", &build_pe64_code_fixture());
    let mut arm64_bytes = Vec::new();
    arm64_bytes.extend_from_slice(&0xD503_201Fu32.to_le_bytes());
    arm64_bytes.extend_from_slice(&0xD65F_03C0u32.to_le_bytes());
    let arm64_path = create_fixture_file(&work_dir, "shell.arm64", &arm64_bytes);

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let engine = FileEngine::new(work_dir.clone(), 4);
    let mut server = McpServer::new(engine, pm);

    let requests = vec![
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plugin_disassembler__disasm_at","arguments":{}}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"open_file","arguments":{"path": pe_path.to_string_lossy()}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"open_file","arguments":{"path": arm64_path.to_string_lossy(), "offset": 4, "focus": false}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"navigate_offset","arguments":{"offset": "0x203"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"plugin_disassembler__detect_arch","arguments":{}}}),
        serde_json::json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"plugin_disassembler__find_prologues","arguments":{}}}),
        serde_json::json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"plugin_disassembler__disasm_at","arguments":{"arch":"x86_64","count":6}}}),
        serde_json::json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"plugin_disassembler__disasm_at","arguments":{"arch":"x86_64","length":16,"count":4}}}),
        serde_json::json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"plugin_disassembler__disasm_at","arguments":{"slot_id":"s2","arch":"arm64","count":2}}}),
        serde_json::json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"plugin_disassembler__basic_blocks","arguments":{"arch":"x86_64","base_va":"0x140001003"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"set_view_mode","arguments":{"view_id":"plugin.disassembler"}}}),
        serde_json::json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"read_viewport","arguments":{}}}),
    ];

    let responses = run_mcp_session(&mut server, &requests);
    let by_id = |id: u64| -> &serde_json::Value {
        responses
            .iter()
            .find(|r| r["id"].as_u64() == Some(id))
            .unwrap_or_else(|| panic!("missing response id {}", id))
    };

    assert!(by_id(2)["error"].is_object() || by_id(2)["result"]["isError"] == true);
    for setup_id in [3u64, 4, 5, 12] {
        assert!(by_id(setup_id)["error"].is_null(), "setup call {} failed: {:?}", setup_id, by_id(setup_id));
    }

    for id in [6u64, 7, 8, 9, 10, 11, 13] {
        let resp = by_id(id);
        assert!(resp["result"]["isError"] != true, "MCP call {} error: {:?}", id, resp);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let decoded: serde_json::Value = toon_format::decode_default(text)
            .unwrap_or_else(|e| panic!("MCP call {} output is not valid Pure-TOON: {}\n{}", id, e, text));
        match id {
            6 => {
                assert_eq!(decoded["format"], "PE32+");
                assert_eq!(decoded["arch"], "x86_64");
                assert_eq!(decoded["entry_file_offset"], "0x203");
            }
            7 => {
                assert!(decoded["hit_count"].as_u64().unwrap_or(0) >= 1);
                assert_eq!(decoded["prologues"][0]["file_offset"], "0x203");
            }
            8 | 9 => {
                assert_eq!(decoded["slice_offset"], "0x203");
                assert_eq!(decoded["instructions"][0]["mnemonic"], "push");
            }
            10 => {
                assert_eq!(decoded["slice_offset"], "0x4");
                assert_eq!(decoded["instructions"][0]["mnemonic"], "ret");
            }
            11 => {
                assert_eq!(decoded["block_count"], 3);
                assert!(decoded["edge_count"].as_u64().unwrap_or(0) >= 2);
            }
            13 => {
                assert!(text.contains("plugin: plugin.disassembler"));
                assert!(text.contains("\t]{address\tbytes\tmnemonic\toperands}:"));
            }
            _ => {}
        }
    }

    // Unlink `shell.arm64` while still open as HeapSnapshot in slot s2 -> CursorSlice must STILL succeed!
    std::fs::remove_file(&arm64_path).unwrap();
    let post_unlink = run_mcp_session(
        &mut server,
        &[serde_json::json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"plugin_disassembler__disasm_at","arguments":{"slot_id":"s2","arch":"arm64","count":2}}})],
    );
    let r14 = &post_unlink[0];
    assert!(r14["result"]["isError"] != true, "unlinked HeapSnapshot CursorSlice failed: {:?}", r14);
    let t14 = r14["result"]["content"][0]["text"].as_str().unwrap();
    let d14: serde_json::Value = toon_format::decode_default(t14).unwrap();
    assert_eq!(d14["instructions"][0]["mnemonic"], "ret");

    let _ = std::fs::remove_dir_all(&work_dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}
