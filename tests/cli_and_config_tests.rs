use std::path::PathBuf;
use std::process::Command;

use hexing_unit::app_config::{AppConfig, CliConfigOverrides};
use hexing_unit::buffered_file::size::parse_offset_or_size;
use hexing_unit::engine::FileEngine;
use hexing_unit::plugin::{
    parse_plugin_tool_specs, validate_plugin_tool_args, PluginToolArgs,
};
use hexing_unit::search::{ParsedSearchQuery, QueryMode, SearchQueryOptions};

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hexing-unit"))
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hexing_phase4a_{}_{}",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_cli_agent_help_and_plugins_toon() {
    let out = Command::new(bin_path())
        .args(["--no-plugins", "--agent-help"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("format: toon-v4.4"));
    assert!(stdout.contains("capabilities["));
    assert!(stdout.contains("plugin_tools["));

    let plugins_out = Command::new(bin_path())
        .args(["--no-plugins", "plugins", "--format", "toon"])
        .output()
        .unwrap();
    assert_eq!(plugins_out.status.code(), Some(0));
    let plugins_stdout = String::from_utf8(plugins_out.stdout).unwrap();
    assert!(plugins_stdout.contains("hex_symbol"));
    assert!(plugins_stdout.contains("plain_text"));
}

#[test]
fn test_cli_config_init_path_show_and_broken_config_recovery() {
    let dir = temp_dir("config_recovery");
    let cfg_path = dir.join("config.toml");

    // Write deliberately broken TOML first.
    std::fs::write(&cfg_path, "this is = [not valid toml\n").unwrap();

    // `config path` MUST still succeed on broken config.
    let path_out = Command::new(bin_path())
        .args(["--config", cfg_path.to_str().unwrap(), "config", "path"])
        .output()
        .unwrap();
    assert_eq!(path_out.status.code(), Some(0));
    assert!(String::from_utf8(path_out.stdout)
        .unwrap()
        .trim()
        .ends_with("config.toml"));

    // `config init` without --force MUST fail with exit 2 because file exists.
    let no_force = Command::new(bin_path())
        .args(["--config", cfg_path.to_str().unwrap(), "config", "init"])
        .output()
        .unwrap();
    assert_eq!(no_force.status.code(), Some(2));

    // `config init --force` MUST recover the broken config cleanly!
    let force_init = Command::new(bin_path())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "config",
            "init",
            "--force",
        ])
        .output()
        .unwrap();
    assert_eq!(force_init.status.code(), Some(0));

    // `config show` now succeeds and emits valid TOML that parses cleanly via AppConfig.
    let show_out = Command::new(bin_path())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--hex-width",
            "32",
            "config",
            "show",
        ])
        .output()
        .unwrap();
    assert_eq!(show_out.status.code(), Some(0));
    let shown_toml = String::from_utf8(show_out.stdout).unwrap();
    assert!(shown_toml.contains("# Effective hexing-unit configuration"));

    let roundtrip_path = dir.join("roundtrip.toml");
    std::fs::write(&roundtrip_path, &shown_toml).unwrap();
    let (loaded, _) = AppConfig::load_with_env(
        Some(&roundtrip_path),
        &CliConfigOverrides::default(),
        |_| None,
    )
    .unwrap();
    assert_eq!(
        loaded.tui.hex_width_mode,
        hexing_unit::app_config::HexWidthMode::Fixed(32)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cli_dump_search_and_diff_exit_codes() {
    let dir = temp_dir("cli_ops");
    let file_a = dir.join("a.bin");
    let file_b = dir.join("b.bin");
    let file_c = dir.join("c.bin");
    std::fs::write(&file_a, b"\x7fELFhello foo\\c world\n").unwrap();
    std::fs::write(&file_b, b"\x7fELFhello foo\\c world\n").unwrap();
    std::fs::write(&file_c, b"\x7fELFhello BAR\\c world!\n").unwrap();

    // Dump toon + plain_text + json
    let dump_toon = Command::new(bin_path())
        .args([
            "--no-plugins",
            "dump",
            file_a.to_str().unwrap(),
            "-o",
            "0x0",
            "-l",
            "8",
            "-w",
            "4",
            "-f",
            "toon",
        ])
        .output()
        .unwrap();
    assert_eq!(dump_toon.status.code(), Some(0));
    let dump_str = String::from_utf8(dump_toon.stdout).unwrap();
    assert!(dump_str.contains("rows[2\t]{offset\thex\tascii}:"));
    assert!(dump_str.contains("7f454c46"));

    // Search hit (hex) -> exit 0
    let hit_hex = Command::new(bin_path())
        .args([
            "--no-plugins",
            "search",
            "--hex",
            "7f 45 4c 46",
            file_a.to_str().unwrap(),
            "-f",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(hit_hex.status.code(), Some(0));
    let json_val: serde_json::Value = serde_json::from_slice(&hit_hex.stdout).unwrap();
    assert_eq!(json_val["match_count"], 1);
    assert_eq!(json_val["matches"][0]["offset"], 0);

    // Search literal containing `\c` -> matches exact `\c` bytes -> exit 0
    let hit_lit = Command::new(bin_path())
        .args([
            "--no-plugins",
            "search",
            "-F",
            r"foo\c",
            file_a.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(hit_lit.status.code(), Some(0));

    // Search miss -> exit 1
    let miss = Command::new(bin_path())
        .args(["--no-plugins", "search", "NOT_FOUND_XYZ", file_a.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(miss.status.code(), Some(1));

    // Search invalid option combo (--hex + --literal) -> exit 2
    let bad_combo = Command::new(bin_path())
        .args([
            "--no-plugins",
            "search",
            "--hex",
            "-F",
            "41",
            file_a.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_combo.status.code(), Some(2));

    // Diff identical -> exit 0
    let diff_eq = Command::new(bin_path())
        .args([
            "--no-plugins",
            "diff",
            file_a.to_str().unwrap(),
            file_b.to_str().unwrap(),
            "-f",
            "toon",
        ])
        .output()
        .unwrap();
    assert_eq!(diff_eq.status.code(), Some(0));
    assert!(String::from_utf8(diff_eq.stdout).unwrap().contains("equal: true"));

    // Diff different -> exit 1 (even with --max-diffs 1)
    let diff_neq = Command::new(bin_path())
        .args([
            "--no-plugins",
            "diff",
            file_a.to_str().unwrap(),
            file_c.to_str().unwrap(),
            "--max-diffs",
            "1",
            "-f",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(diff_neq.status.code(), Some(1));
    let diff_json: serde_json::Value = serde_json::from_slice(&diff_neq.stdout).unwrap();
    assert_eq!(diff_json["equal"], false);

    // Diff missing file -> exit 2
    let diff_err = Command::new(bin_path())
        .args([
            "--no-plugins",
            "diff",
            file_a.to_str().unwrap(),
            dir.join("missing.bin").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(diff_err.status.code(), Some(2));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_parse_offset_or_size_and_search_query_options() {
    assert_eq!(parse_offset_or_size("0").unwrap(), 0);
    assert_eq!(parse_offset_or_size("0x10").unwrap(), 16);
    assert_eq!(parse_offset_or_size("0XFF").unwrap(), 255);
    assert_eq!(parse_offset_or_size("4KiB").unwrap(), 4096);
    assert_eq!(parse_offset_or_size("1MiB").unwrap(), 1024 * 1024);
    assert!(parse_offset_or_size("-1").is_err());
    assert!(parse_offset_or_size("+5").is_err());
    assert!(parse_offset_or_size("0x").is_err());
    assert!(parse_offset_or_size("18446744073709551616").is_err());

    // Literal mode must NOT strip \c
    let parsed_lit = ParsedSearchQuery::parse_with_options(
        r"abc\c",
        SearchQueryOptions {
            mode: QueryMode::Text,
            literal: true,
            case_insensitive: None,
        },
    )
    .unwrap();
    assert!(parsed_lit.regex.as_ref().unwrap().is_match(br"abc\c"));
    assert!(!parsed_lit.regex.as_ref().unwrap().is_match(b"abc"));

    // Empty post-strip \c must be rejected cleanly
    assert!(ParsedSearchQuery::parse_with_options(r"\c", SearchQueryOptions::default()).is_err());
    assert!(ParsedSearchQuery::parse_with_options(
        "41",
        SearchQueryOptions {
            mode: QueryMode::Hex,
            literal: true,
            case_insensitive: None,
        }
    )
    .is_err());
}

#[test]
fn test_read_slot_slice_and_plugin_tool_validation() {
    let dir = temp_dir("slice_and_plugin");
    let file = dir.join("data.bin");
    std::fs::write(&file, b"0123456789ABCDEF").unwrap();

    let cfg = AppConfig::default();
    let mut engine = FileEngine::with_config(dir.clone(), &cfg);
    engine.open_file(&file).unwrap();
    let slot_id = engine.slots.focus_id().unwrap();

    // Cap enforcement before allocation
    assert!(engine.read_slot_slice(Some(slot_id), 0, 1024, 64).is_err());

    // Zero-length read & normal read
    let zero = engine.read_slot_slice(Some(slot_id), 4, 0, 64).unwrap();
    assert!(zero.bytes.is_empty());
    assert!(!zero.eof);

    let slice = engine.read_slot_slice(Some(slot_id), 10, 16, 64).unwrap();
    assert_eq!(slice.bytes, b"ABCDEF");
    assert!(slice.eof);

    // Pin fast path
    let _ = engine.slots.pin_region(Some(slot_id), 2, 6, None).unwrap();
    let pinned_read = engine.read_slot_slice(Some(slot_id), 2, 6, 64).unwrap();
    assert_eq!(pinned_read.bytes, b"234567");

    // PluginToolSpec + validate_plugin_tool_args
    let schema = r#"{"tools":[{"name":"decode","description":"Decode header","agent_hint":"Run on ELF","inputSchema":{"type":"object","additionalProperties":false,"required":["count"],"properties":{"count":{"type":"integer"}}}}]}"#;
    let specs = parse_plugin_tool_specs("elf", "elf", schema);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].agent_hint.as_deref(), Some("Run on ELF"));
    assert!(specs[0].mcp_input_schema["properties"].get("slot_id").is_some());

    // Host routing keys stripped safely even under additionalProperties: false
    let ok_args = PluginToolArgs::from_json_object_str(r#"{"count":4,"slot_id":1,"offset":0,"length":64}"#).unwrap();
    let clean = validate_plugin_tool_args(&specs[0], &ok_args).unwrap();
    assert_eq!(clean.as_map().len(), 1);
    assert_eq!(clean.as_map()["count"], 4);

    // Float rejected for JSON Schema integer
    let float_args = PluginToolArgs::from_json_object_str(r#"{"count":1.5}"#).unwrap();
    assert!(validate_plugin_tool_args(&specs[0], &float_args).is_err());

    // Missing required rejected
    let missing_args = PluginToolArgs::empty();
    assert!(validate_plugin_tool_args(&specs[0], &missing_args).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn test_cli_search_human_sanitizes_control_and_bidi_and_version_flag_works() {
    let dir = temp_dir("search_human_bidi_version");
    let file = dir.join("bidi.bin");
    // Contains ASCII control (\x1b[31m, \x00) and Trojan Source RLO U+202E alongside safe UTF-8
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"TAG:\x1b[31m\x00");
    bytes.extend_from_slice("safe\u{202e}evil".as_bytes());
    std::fs::write(&file, &bytes).unwrap();

    let args = hexing_unit::cli::SearchArgs {
        pattern: "TAG:".to_string(),
        files: vec![file.clone()],
        hex: false,
        literal: true,
        ignore_case: false,
        offset: "0".to_string(),
        length: None,
        max_matches: 10,
        context_bytes: 0,
        format: hexing_unit::cli::OutputFormat::Human,
    };
    let mut out = Vec::new();
    let code = hexing_unit::cli::run_search_command(
        &args,
        &hexing_unit::backing::BackingConfig::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let rendered = String::from_utf8(out).unwrap();
    assert!(!rendered.contains('\u{202e}'), "raw U+202E leaked into human CLI output");
    assert!(!rendered.contains('\x1b'), "raw ESC leaked into human CLI output");
    assert!(!rendered.contains('\0'), "raw NUL leaked into human CLI output");
    assert!(rendered.contains("TAG:"));

    // Verify compiled binary supports --version / -V
    let bin = env!("CARGO_BIN_EXE_hexing-unit");
    let ver = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(ver.status.success(), "--version exited non-zero: {:?}", ver);
    let stdout = String::from_utf8_lossy(&ver.stdout);
    assert!(stdout.contains("hexing-unit"), "unexpected --version output: {}", stdout);

    let _ = std::fs::remove_dir_all(&dir);
}
