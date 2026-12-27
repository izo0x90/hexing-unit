use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hexing_unit::backing::{BackingConfig, BackingMode, FileBacking};
use hexing_unit::cli::{
    run_context_command, run_search_command, ContextArgs, OutputFormat, SearchArgs,
};
use hexing_unit::config::{AppAction, TuiRuntimeConfig};
use hexing_unit::engine::FileEngine;
use hexing_unit::hex_pattern::{
    is_auto_backslash_masked_hex, is_auto_masked_hex, MaskedHexPattern, MatchStep,
    MAX_HEX_PATTERN_BYTES,
};
use hexing_unit::mcp::{McpError, McpServer};
use hexing_unit::plugin::PluginManager;
use hexing_unit::search::{ParsedSearchQuery, QueryMode, SearchQueryOptions};
use hexing_unit::search_context::{
    MAX_SEARCH_CONTEXT_BYTES, MAX_SEARCH_CONTEXT_MATCH_BYTES, MAX_SEARCH_HISTORY_PER_SLOT,
    SLOT_INFO_SEARCH_HISTORY_LIMIT,
};
use hexing_unit::search_stream::{stream_search_range, SearchBudget, SearchDirection};
use hexing_unit::ui::{FooterState, UIApp};
use ratatui::layout::Rect;
use toon_format::decode_default;

fn unique_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hexing_stage3a_{}_{}_{}",
        label,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn decode_toon_str(text: &str) -> serde_json::Value {
    decode_default::<serde_json::Value>(text).unwrap_or_else(|e| {
        panic!("TOON decode failed: {e}\n--- RAW TOON ---\n{text}\n--- END ---");
    })
}

fn mcp_toon_value(resp: &serde_json::Value) -> serde_json::Value {
    let text = resp["content"][0]["text"]
        .as_str()
        .expect("MCP response content[0].text");
    decode_toon_str(text)
}

#[test]
fn test_masked_hex_grammar_rejections_and_auto_mode_safety() {
    // Strict valid forms
    let p1 = MaskedHexPattern::parse_strict("48 8b ?? 4? ?5 0x4? 0x?? ? c3").unwrap();
    assert_eq!(p1.len(), 9);
    assert!(p1.has_wildcards());
    assert_eq!(p1.normalized(), "48 8b ?? 4? ?5 4? ?? ?? c3");

    let p2 = MaskedHexPattern::parse_strict(r"\x48\x??\x4?\x?5\xc3").unwrap();
    assert_eq!(p2.len(), 5);
    assert!(p2.has_wildcards());
    assert_eq!(p2.normalized(), "48 ?? 4? ?5 c3");

    let p3 = MaskedHexPattern::parse_strict("488b05c3").unwrap();
    assert_eq!(p3.len(), 4);
    assert!(!p3.has_wildcards());

    // Strict rejections
    for bad in [
        "",
        "   ",
        "??",
        "?? ??",
        "? ?",
        r"\x",
        "0x",
        "0x?",
        "488",
        "4g 55",
        r"\x48\x",
        "0x123",
    ] {
        assert!(
            MaskedHexPattern::parse_strict(bad).is_err(),
            "expected strict parse error for '{bad}'"
        );
    }

    // Exceeds MAX_HEX_PATTERN_BYTES
    let too_long = vec!["41"; MAX_HEX_PATTERN_BYTES + 1].join(" ");
    assert!(MaskedHexPattern::parse_strict(&too_long).is_err());
    let at_limit = vec!["41"; MAX_HEX_PATTERN_BYTES].join(" ");
    assert_eq!(
        MaskedHexPattern::parse_strict(&at_limit).unwrap().len(),
        MAX_HEX_PATTERN_BYTES
    );

    // Auto mode safety: regex-looking queries must NOT be hijacked as masked hex
    for stay_regex in ["a? b?", "ab ?", "??", "0x?", "a?b?", "48 ?", "deadbeef"] {
        assert!(
            !is_auto_masked_hex(stay_regex),
            "'{stay_regex}' should not trigger auto masked hex"
        );
    }
    assert!(is_auto_masked_hex("48 8b ?? 4? c3"));
    assert!(is_auto_masked_hex("48 ?? 8b"));
    assert!(is_auto_backslash_masked_hex(r"\x48\x??\x4?\xc3"));
    assert!(!is_auto_backslash_masked_hex(r"\x??\x??"));

    let auto_regex = ParsedSearchQuery::parse("a? b?").unwrap();
    assert!(!auto_regex.is_hex);
    let auto_hex = ParsedSearchQuery::parse("48 8b ?? 4? c3").unwrap();
    assert!(auto_hex.is_hex);
    assert_eq!(auto_hex.normalized_hex.as_deref(), Some("48 8b ?? 4? c3"));
    let auto_bs = ParsedSearchQuery::parse(r"\x48\x??\x4?\xc3").unwrap();
    assert!(auto_bs.is_hex);
}

#[test]
fn test_masked_hex_overlapping_anchor_swar_nibble_and_cancel_timeout() {
    let cancel = AtomicBool::new(false);

    // Overlapping anchor: `AA AA ??` inside `AA AA AA 01`
    let pat = MaskedHexPattern::parse_strict("AA AA ??").unwrap();
    let hay = [0xAA, 0xAA, 0xAA, 0x01];
    assert_eq!(
        pat.find_in_range(&hay, 0, hay.len(), &cancel, None),
        MatchStep::Found(0, 3)
    );
    assert_eq!(
        pat.find_in_range(&hay, 1, hay.len(), &cancel, None),
        MatchStep::Found(1, 4)
    );
    assert_eq!(
        pat.find_in_range(&hay, 2, hay.len(), &cancel, None),
        MatchStep::None
    );

    // Pure nibble-wildcard pattern exercises SWAR NibbleByte anchor across aligned & unaligned positions
    let nib = MaskedHexPattern::parse_strict("4? ?5 6?").unwrap();
    let mut buf = vec![0x00u8; 64];
    buf[7] = 0x4A;
    buf[8] = 0xF5;
    buf[9] = 0x61;
    buf[33] = 0x40;
    buf[34] = 0x05;
    buf[35] = 0x6F;
    assert_eq!(
        nib.find_in_range(&buf, 0, buf.len(), &cancel, None),
        MatchStep::Found(7, 10)
    );
    assert_eq!(
        nib.find_in_range(&buf, 10, buf.len(), &cancel, None),
        MatchStep::Found(33, 36)
    );
    assert_eq!(
        nib.find_in_range(&buf, 36, buf.len(), &cancel, None),
        MatchStep::None
    );

    // Padding-avoiding anchor: `00 00 48 8b ??` matches cleanly amidst zeroes
    let pad_pat = MaskedHexPattern::parse_strict("00 00 48 8b ??").unwrap();
    let mut zeroes = vec![0x00u8; 256];
    zeroes[120..125].copy_from_slice(&[0x00, 0x00, 0x48, 0x8B, 0xDE]);
    assert_eq!(
        pad_pat.find_in_range(&zeroes, 0, zeroes.len(), &cancel, None),
        MatchStep::Found(120, 125)
    );

    // Pre-cancelled token terminates immediately inside SWAR loop
    let big = vec![0x41u8; 64 * 1024];
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        nib.find_in_range(&big, 0, big.len(), &cancel, None),
        MatchStep::Cancelled
    );
    cancel.store(false, Ordering::Relaxed);

    // Already-expired deadline terminates with TimedOut
    let expired = Instant::now().checked_sub(Duration::from_secs(1));
    assert_eq!(
        nib.find_in_range(&big, 0, big.len(), &cancel, expired),
        MatchStep::TimedOut
    );
}

#[test]
fn test_masked_hex_streaming_boundary_straddling_all_three_backings() {
    let dir = unique_temp_dir("backings");
    let file = dir.join("payload.bin");
    // 40-byte masked pattern placed across tiny chunk boundaries
    let mut data = vec![0x11u8; 4096];
    let mut pattern_tokens = Vec::new();
    let mut sig = Vec::new();
    for i in 0..40u8 {
        if i % 5 == 2 {
            sig.push(0x99);
            pattern_tokens.push("??".to_string());
        } else if i % 5 == 3 {
            sig.push(0x40 | (i & 0x0F));
            pattern_tokens.push("4?".to_string());
        } else {
            let b = 0xA0 + i;
            sig.push(b);
            pattern_tokens.push(format!("{b:02x}"));
        }
    }
    let offsets = [13usize, 1019, 2040, 4056];
    for &off in &offsets {
        data[off..off + sig.len()].copy_from_slice(&sig);
    }
    std::fs::write(&file, &data).unwrap();
    let query = pattern_tokens.join(" ");
    let opts = SearchQueryOptions {
        mode: QueryMode::Hex,
        literal: false,
        case_insensitive: None,
    };
    let cancel = AtomicBool::new(false);
    // Tiny chunk_bytes (16) and overlap_bytes (8) force sanitize_budget_for_matcher to expand!
    let tiny_budget = SearchBudget {
        max_matches: 100,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: 16,
        overlap_bytes: 8,
        include_preview: false,
    };

    for mode in [BackingMode::Snapshot, BackingMode::Mmap, BackingMode::PagedPread] {
        let cfg = BackingConfig {
            mode,
            heap_snapshot_threshold: 0,
            ..BackingConfig::default()
        };
        let backing = FileBacking::open(&file, &cfg).unwrap();
        let mut handle = backing.read_handle();

        let fwd = stream_search_range(
            &mut handle,
            &file,
            &query,
            opts,
            0,
            None,
            SearchDirection::Forward,
            tiny_budget,
            &cancel,
            None,
        )
        .unwrap();
        assert!(fwd.done);
        let fwd_starts: Vec<u64> = fwd.matches.iter().map(|m| m.start).collect();
        assert_eq!(
            fwd_starts,
            offsets.iter().map(|&o| o as u64).collect::<Vec<_>>(),
            "forward mismatch for {mode:?}"
        );

        let bwd = stream_search_range(
            &mut handle,
            &file,
            &query,
            opts,
            data.len() as u64,
            None,
            SearchDirection::Backward,
            tiny_budget,
            &cancel,
            None,
        )
        .unwrap();
        assert!(bwd.done);
        let bwd_starts: Vec<u64> = bwd.matches.iter().map(|m| m.start).collect();
        assert_eq!(bwd_starts, offsets.iter().map(|&o| o as u64).collect::<Vec<_>>(), "backward mismatch for {mode:?}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mcp_search_context_read_context_history_and_toon_oracle() {
    let dir = unique_temp_dir("mcp_stage3a");
    let f1 = dir.join("alpha.bin");
    let f2 = dir.join("beta.bin");

    let mut d1 = vec![b'A'; 1024];
    // Embed masked signature `48 8b ?? 4? c3` at 0x40 and 0x120
    d1[0x40..0x45].copy_from_slice(&[0x48, 0x8B, 0xDE, 0x42, 0xC3]);
    d1[0x120..0x125].copy_from_slice(&[0x48, 0x8B, 0x00, 0x4F, 0xC3]);
    // Embed all-digit hex bytes (0x00 0x01 0x23 0x45) right after 0x10 for TOON quoting check
    d1[0x10..0x14].copy_from_slice(&[0x00, 0x01, 0x23, 0x45]);
    // Embed long 300-byte match for MAX_SEARCH_CONTEXT_MATCH_BYTES cap test
    d1[0x180..0x180 + 300].fill(b'Z');
    std::fs::write(&f1, &d1).unwrap();

    let mut d2 = vec![b'B'; 256];
    d2[0x30..0x35].copy_from_slice(&[0x48, 0x8B, 0x77, 0x49, 0xC3]);
    std::fs::write(&f2, &d2).unwrap();

    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, PluginManager::default());

    // 0. Empty slot_info oracle roundtrip (includes search_history_total=0, search_history=[])
    let empty_info = server
        .handle_tool_call("slot_info", serde_json::json!({}))
        .unwrap();
    let empty_val = mcp_toon_value(&empty_info);
    assert_eq!(empty_val["file_open"], false);
    assert_eq!(empty_val["search_history_total"], 0);
    assert_eq!(empty_val["search_history"], serde_json::json!([]));

    // 1. Open both slots (s1 focus, s2 ambient)
    let o1 = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": f1.to_string_lossy() }),
        )
        .unwrap();
    let s1 = mcp_toon_value(&o1)["slot_id"].as_str().unwrap().to_string();
    let o2 = server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": f2.to_string_lossy(), "focus": false }),
        )
        .unwrap();
    let s2 = mcp_toon_value(&o2)["slot_id"].as_str().unwrap().to_string();

    // 2. Backwards-compat search (context_bytes omitted -> 0 -> no context columns)
    let r0 = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "48 8b ?? 4? c3", "mode": "hex" }),
        )
        .unwrap();
    let v0 = mcp_toon_value(&r0);
    assert_eq!(v0["match_count"], 2);
    assert!(v0.get("context_bytes").is_none());
    assert!(v0["matches"][0].get("ctx_hex").is_none());

    // 3. Single-slot search WITH context_bytes=8
    let r1 = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "48 8b ?? 4? c3", "mode": "hex", "context_bytes": 8 }),
        )
        .unwrap();
    let v1 = mcp_toon_value(&r1);
    assert_eq!(v1["context_bytes"], 8);
    assert_eq!(v1["matches"][0]["offset"], 0x40);
    assert_eq!(v1["matches"][0]["ctx_start"], 0x38);
    let ctx_hex_0 = v1["matches"][0]["ctx_hex"].as_str().unwrap();
    assert_eq!(ctx_hex_0.len(), (8 + 5 + 8) * 2);
    assert!(ctx_hex_0.contains("488bde42c3"));

    // 4. context_bytes > 512 rejected as InvalidArgs
    let err_cb = server.handle_tool_call(
        "search",
        serde_json::json!({
            "query": "48 8b",
            "mode": "hex",
            "context_bytes": MAX_SEARCH_CONTEXT_BYTES + 1
        }),
    );
    assert!(matches!(err_cb, Err(McpError::InvalidArgs(_))));

    // 5. Large regex match (>256B) caps match portion of context window
    let r_big = server
        .handle_tool_call(
            "search",
            serde_json::json!({ "query": "Z+", "mode": "text", "context_bytes": 4 }),
        )
        .unwrap();
    let v_big = mcp_toon_value(&r_big);
    assert_eq!(v_big["matches"][0]["length"], 300);
    let big_ctx_hex = v_big["matches"][0]["ctx_hex"].as_str().unwrap();
    assert_eq!(
        big_ctx_hex.len(),
        (4 + MAX_SEARCH_CONTEXT_MATCH_BYTES + 4) * 2
    );

    // 6. Multi-slot search with context_bytes=4 across all_slots
    let r_multi = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "48 8b ?? 4? c3",
                "mode": "hex",
                "scope": "all_slots",
                "context_bytes": 4
            }),
        )
        .unwrap();
    let v_multi = mcp_toon_value(&r_multi);
    assert_eq!(v_multi["match_count"], 3);
    assert_eq!(v_multi["context_bytes"], 4);
    assert_eq!(v_multi["matches"][2]["slot_id"], s2);
    assert_eq!(v_multi["matches"][2]["offset"], 0x30);
    assert_eq!(v_multi["matches"][2]["ctx_start"], 0x2C);
    assert!(v_multi["matches"][2]["ctx_hex"]
        .as_str()
        .unwrap()
        .contains("488b7749c3"));

    // 7. read_context: BOF, EOF, offset == file_size, offset > file_size, pinned fast path, omitted offset
    let rc_bof = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 4, "before_bytes": 64, "after_bytes": 16 }),
        )
        .unwrap();
    let v_bof = mcp_toon_value(&rc_bof);
    assert_eq!(v_bof["window_start"], 0);
    assert_eq!(v_bof["before_len"], 4);
    assert_eq!(v_bof["after_len"], 16);
    assert_eq!(v_bof["bof"], true);
    assert_eq!(v_bof["eof"], false);

    // All-digit hex quoting check at offset 0x10
    let rc_digits = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 0x10, "before_bytes": 0, "after_bytes": 4 }),
        )
        .unwrap();
    let v_digits = mcp_toon_value(&rc_digits);
    assert_eq!(v_digits["before_hex"], "");
    assert_eq!(v_digits["after_hex"], "00012345");

    // offset == file_size
    let rc_at_eof = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 1024, "before_bytes": 8, "after_bytes": 8 }),
        )
        .unwrap();
    let v_at_eof = mcp_toon_value(&rc_at_eof);
    assert_eq!(v_at_eof["before_len"], 8);
    assert_eq!(v_at_eof["after_len"], 0);
    assert_eq!(v_at_eof["eof"], true);

    // offset > file_size
    let rc_past = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 9999, "before_bytes": 8, "after_bytes": 8 }),
        )
        .unwrap();
    let v_past = mcp_toon_value(&rc_past);
    assert_eq!(v_past["length"], 0);
    assert_eq!(v_past["bof"], false);
    assert_eq!(v_past["eof"], true);

    // before + after > max_read_bytes rejected as InvalidArgs
    let too_wide = server.mcp_config.max_read_bytes as u64 + 1;
    assert!(matches!(
        server.handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 0, "before_bytes": too_wide, "after_bytes": 0 })
        ),
        Err(McpError::InvalidArgs(_))
    ));

    // Pin region and verify read_context serves pinned bytes cleanly; navigate Ambient slot cursor and omit offset
    server
        .handle_tool_call(
            "pin_region",
            serde_json::json!({ "slot_id": s2, "offset": 0x20, "len": 64 }),
        )
        .unwrap();
    server
        .handle_tool_call(
            "navigate_offset",
            serde_json::json!({ "slot_id": s2, "offset": 0x30 }),
        )
        .unwrap();
    let rc_amb = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "slot_id": s2, "before_bytes": 4, "after_bytes": 5 }),
        )
        .unwrap();
    let v_amb = mcp_toon_value(&rc_amb);
    assert_eq!(v_amb["slot_id"], s2);
    assert_eq!(v_amb["anchor_offset"], 0x30);
    assert_eq!(v_amb["after_hex"], "488b7749c3");

    // 8. Per-slot search_history & slot_info preview & clear
    let sh1 = server
        .handle_tool_call("search_history", serde_json::json!({ "slot_id": s1 }))
        .unwrap();
    let v_sh1 = mcp_toon_value(&sh1);
    assert_eq!(v_sh1["slot_id"], s1);
    assert_eq!(v_sh1["total"], 4); // r0, r1, r_big, r_multi
    assert_eq!(v_sh1["entries"].as_array().unwrap().len(), 4);

    let sh2 = server
        .handle_tool_call("search_history", serde_json::json!({ "slot_id": s2 }))
        .unwrap();
    let v_sh2 = mcp_toon_value(&sh2);
    assert_eq!(v_sh2["slot_id"], s2);
    assert_eq!(v_sh2["total"], 1); // only r_multi scanned s2

    // Invalid limits rejected
    assert!(matches!(
        server.handle_tool_call("search_history", serde_json::json!({ "limit": 0 })),
        Err(McpError::InvalidArgs(_))
    ));
    assert!(matches!(
        server.handle_tool_call(
            "search_history",
            serde_json::json!({ "limit": MAX_SEARCH_HISTORY_PER_SLOT + 1 })
        ),
        Err(McpError::InvalidArgs(_))
    ));

    // Ring eviction beyond 32 entries + slot_info cap at SLOT_INFO_SEARCH_HISTORY_LIMIT (8)
    for i in 0..35usize {
        server
            .handle_tool_call(
                "search",
                serde_json::json!({ "slot_id": s1, "query": format!("MISS_{i}"), "mode": "text" }),
            )
            .unwrap();
    }
    let si1 = server
        .handle_tool_call("slot_info", serde_json::json!({ "slot_id": s1 }))
        .unwrap();
    let v_si1 = mcp_toon_value(&si1);
    assert_eq!(v_si1["search_history_total"], MAX_SEARCH_HISTORY_PER_SLOT);
    assert_eq!(
        v_si1["search_history"].as_array().unwrap().len(),
        SLOT_INFO_SEARCH_HISTORY_LIMIT
    );
    assert_eq!(v_si1["search_history"][0]["query"], "MISS_34");

    // Clear s1 history; s2 stays untouched; next search seq continues monotonically
    let cleared = server
        .handle_tool_call(
            "search_history",
            serde_json::json!({ "slot_id": s1, "clear": true }),
        )
        .unwrap();
    let v_cleared = mcp_toon_value(&cleared);
    assert_eq!(v_cleared["cleared_count"], MAX_SEARCH_HISTORY_PER_SLOT);
    assert_eq!(v_cleared["total"], 0);
    assert_eq!(v_cleared["entries"], serde_json::json!([]));

    let sh2_after = server
        .handle_tool_call("search_history", serde_json::json!({ "slot_id": s2 }))
        .unwrap();
    assert_eq!(mcp_toon_value(&sh2_after)["total"], 1);

    server
        .handle_tool_call(
            "search",
            serde_json::json!({ "slot_id": s1, "query": "AFTER_CLEAR", "mode": "text" }),
        )
        .unwrap();
    let sh1_next = server
        .handle_tool_call("search_history", serde_json::json!({ "slot_id": s1 }))
        .unwrap();
    let v_sh1_next = mcp_toon_value(&sh1_next);
    assert_eq!(v_sh1_next["total"], 1);
    assert!(v_sh1_next["entries"][0]["seq"].as_u64().unwrap() > MAX_SEARCH_HISTORY_PER_SLOT as u64);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cli_wildcard_search_context_and_context_subcommand() {
    let dir = unique_temp_dir("cli_stage3a");
    let file = dir.join("sample.bin");
    let mut data = vec![b'.'; 128];
    data[0x20..0x25].copy_from_slice(&[0x48, 0x8B, 0xAA, 0x47, 0xC3]);
    std::fs::write(&file, &data).unwrap();
    let backing_cfg = BackingConfig::default();

    // 1. CLI search --hex with wildcards + -C 8 in Human, Toon (oracle), and Json
    for fmt in [OutputFormat::Human, OutputFormat::Toon, OutputFormat::Json] {
        let args = SearchArgs {
            pattern: "48 8b ?? 4? c3".to_string(),
            files: vec![file.clone()],
            hex: true,
            literal: false,
            ignore_case: false,
            offset: "0".to_string(),
            length: None,
            max_matches: 0,
            context_bytes: 8,
            format: fmt,
        };
        let mut out = Vec::new();
        let code = run_search_command(&args, &backing_cfg, &mut out).unwrap();
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        match fmt {
            OutputFormat::Human => {
                assert!(text.contains("0x20 (5B):"));
                assert!(text.contains("ctx [0x18+21B]:"));
                assert!(text.contains("488baa47c3"));
            }
            OutputFormat::Toon => {
                let decoded = decode_toon_str(&text);
                assert_eq!(decoded["context_bytes"], 8);
                assert_eq!(decoded["match_count"], 1);
                assert!(decoded["matches"][0]["ctx_hex"]
                    .as_str()
                    .unwrap()
                    .contains("488baa47c3"));
            }
            OutputFormat::Json => {
                let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["context_bytes"], 8);
                assert_eq!(parsed["matches"][0]["ctx_start"], 0x18);
            }
        }
    }

    // 2. CLI search -C > 512 returns usage error (exit 2)
    let bad_args = SearchArgs {
        pattern: "48 8b".to_string(),
        files: vec![file.clone()],
        hex: true,
        literal: false,
        ignore_case: false,
        offset: "0".to_string(),
        length: None,
        max_matches: 0,
        context_bytes: MAX_SEARCH_CONTEXT_BYTES + 1,
        format: OutputFormat::Human,
    };
    let err = run_search_command(&bad_args, &backing_cfg, &mut Vec::new()).unwrap_err();
    assert_eq!(err.exit_code, 2);

    // 3. CLI context command: Human (normal + anchor at window end + past EOF), Toon (oracle), Json
    for fmt in [OutputFormat::Human, OutputFormat::Toon, OutputFormat::Json] {
        let c_args = ContextArgs {
            file: file.clone(),
            offset: "0x20".to_string(),
            before: "16".to_string(),
            after: "16".to_string(),
            format: fmt,
        };
        let mut out = Vec::new();
        let code = run_context_command(&c_args, &backing_cfg, 1024, &mut out).unwrap();
        assert_eq!(code, 0);
        let text = String::from_utf8(out).unwrap();
        match fmt {
            OutputFormat::Human => {
                assert!(text.contains("Context anchor=0x20 window=[0x10..0x30)"));
                assert!(text.contains("> 00000020"));
            }
            OutputFormat::Toon => {
                let decoded = decode_toon_str(&text);
                assert_eq!(decoded["anchor_offset"], 0x20);
                assert_eq!(decoded["before_len"], 16);
                assert_eq!(decoded["after_len"], 16);
                assert!(decoded["after_hex"]
                    .as_str()
                    .unwrap()
                    .starts_with("488baa47c3"));
            }
            OutputFormat::Json => {
                let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["window_start"], 0x10);
                assert_eq!(parsed["window_end"], 0x30);
            }
        }
    }

    // Anchor at window end (after == 0) & anchor beyond EOF
    let mut end_out = Vec::new();
    run_context_command(
        &ContextArgs {
            file: file.clone(),
            offset: "0x20".to_string(),
            before: "16".to_string(),
            after: "0".to_string(),
            format: OutputFormat::Human,
        },
        &backing_cfg,
        1024,
        &mut end_out,
    )
    .unwrap();
    assert!(String::from_utf8(end_out)
        .unwrap()
        .contains("(anchor at window end)"));

    let mut past_out = Vec::new();
    run_context_command(
        &ContextArgs {
            file: file.clone(),
            offset: "0x1000".to_string(),
            before: "16".to_string(),
            after: "16".to_string(),
            format: OutputFormat::Human,
        },
        &backing_cfg,
        1024,
        &mut past_out,
    )
    .unwrap();
    assert!(String::from_utf8(past_out)
        .unwrap()
        .contains("beyond EOF"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_tui_search_prompt_history_recall_key_isolation_and_slot_scoping() {
    let dir = unique_temp_dir("tui_hist");
    let f1 = dir.join("one.bin");
    let f2 = dir.join("two.bin");
    std::fs::write(&f1, b"hello world 488baa42c3 tail").unwrap();
    std::fs::write(&f2, b"second slot payload here").unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&f1).unwrap();
    let s1 = engine.slots.focus_id().unwrap();
    let s2 = engine
        .open_slot_with_options(&f2, None, None, None, false)
        .unwrap()
        .slot_id;

    // Seed focus slot (s1) history via synchronous searches (including consecutive duplicate)
    engine.search_sync("hello".to_string(), 0, 100, 4096).unwrap();
    engine.search_sync("48 8b ?? 4? c3".to_string(), 0, 100, 4096).unwrap();
    engine.search_sync("48 8b ?? 4? c3".to_string(), 0, 100, 4096).unwrap();
    // Seed ambient slot (s2) history independently
    engine.search_slot_sync(Some(s2), "payload".to_string(), 0, 100, 4096).unwrap();

    let mut app = UIApp::with_plugin_manager(
        engine,
        TuiRuntimeConfig::default(),
        PluginManager::default(),
        Rect::new(0, 0, 100, 30),
    );

    // Open `/` search prompt, type draft, recall older/newer deduplicated queries
    app.dispatch_action(AppAction::Search).unwrap();
    assert_eq!(app.footer_state, FooterState::SearchPrompt);
    for ch in "draft".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    assert_eq!(app.search_input, "draft");

    // Unhandled action (e.g. MoveCursorRight / Quit) during SearchPrompt must NOT mutate viewport or exit
    let cursor_before = app.get_cursor_offset();
    app.dispatch_action(AppAction::MoveCursorRight).unwrap();
    app.dispatch_action(AppAction::Quit).unwrap();
    assert_eq!(app.get_cursor_offset(), cursor_before);
    assert_eq!(app.footer_state, FooterState::SearchPrompt);

    // Up recalls newest ("48 8b ?? 4? c3"), second Up skips consecutive duplicate to "hello"
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.search_input, "48 8b ?? 4? c3");
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.search_input, "hello");
    // Clamps at oldest
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.search_input, "hello");

    // Down returns to newest, then restores "draft"
    app.dispatch_action(AppAction::MoveCursorDown).unwrap();
    assert_eq!(app.search_input, "48 8b ?? 4? c3");
    app.dispatch_action(AppAction::MoveCursorDown).unwrap();
    assert_eq!(app.search_input, "draft");

    // Dismiss prompt, then press Esc (CancelSearch) in Normal mode -> history MUST survive!
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert_eq!(app.footer_state, FooterState::Normal);
    app.dispatch_action(AppAction::CancelSearch).unwrap();
    assert!(app.engine.grep_state.matches.is_empty());
    assert_eq!(app.engine.grep_state.history.len(), 3);

    // Switch focus to s2 -> `/` Up recalls s2's history ("payload"), NOT s1's!
    app.engine.focus_slot(s2).unwrap();
    app.sync_active_slot_layer();
    app.dispatch_action(AppAction::Search).unwrap();
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.search_input, "payload");
    assert_ne!(s1, s2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_hex_utf8_dos_and_multibyte_case_suffix() {
    // 1. Strict hex rejects non-ASCII UTF-8 bytes without panicking or miscounting length
    for bad in ["48é", "48 😀", "éé", "0xé", r"\xé"] {
        assert!(
            MaskedHexPattern::parse_strict(bad).is_err(),
            "expected strict parse error for non-ASCII '{bad}'"
        );
    }

    // 2. Single oversized contiguous hex token (> MAX_HEX_PATTERN_BYTES * 2 chars) rejected upfront
    let huge_token = "41".repeat(MAX_HEX_PATTERN_BYTES + 1);
    assert!(MaskedHexPattern::parse_strict(&huge_token).is_err());

    // 3. Backslash masked hex with leading/trailing whitespace and exceeding max len
    assert!(is_auto_backslash_masked_hex(r"  \x48\x??\xc3  "));
    let huge_bs = format!("{}{}", r"\x41".repeat(MAX_HEX_PATTERN_BYTES), r"\x??");
    assert!(ParsedSearchQuery::parse_with_options(
        &huge_bs,
        SearchQueryOptions {
            mode: QueryMode::Auto,
            literal: false,
            case_insensitive: None,
        }
    )
    .is_err());

    // 4. Multibyte UTF-8 text queries do not panic in strip_unescaped_case_suffix
    for q in ["éa", "你好", "😀", "café\\c", "你好\\C", "😀\\\\c"] {
        let parsed = ParsedSearchQuery::parse(q).unwrap();
        assert!(!parsed.is_hex, "expected text query for '{q}'");
    }

    // 5. mode: "hex" with case_insensitive: Some(false) succeeds (only Some(true) is rejected)
    let ok_hex = ParsedSearchQuery::parse_with_options(
        "48 8b ??",
        SearchQueryOptions {
            mode: QueryMode::Hex,
            literal: false,
            case_insensitive: Some(false),
        },
    );
    assert!(ok_hex.is_ok());
    let err_hex = ParsedSearchQuery::parse_with_options(
        "48 8b ??",
        SearchQueryOptions {
            mode: QueryMode::Hex,
            literal: false,
            case_insensitive: Some(true),
        },
    );
    assert!(err_hex.is_err());
}

#[test]
fn test_audit_regressions_timeout_overflow_and_backward_self_overlap() {
    let dir = unique_temp_dir("bwd_overlap");
    let file = dir.join("aa.bin");
    // 10 identical 0xAA bytes; searching backward for `AA AA ??` across tiny chunks
    // must never emit overlapping matches across chunk boundaries!
    let data = vec![0xAAu8; 10];
    std::fs::write(&file, &data).unwrap();

    let opts = SearchQueryOptions {
        mode: QueryMode::Hex,
        literal: false,
        case_insensitive: None,
    };
    let cancel = AtomicBool::new(false);
    // Test BOTH timeout_ms = u64::MAX (no Instant::now() + Duration overflow panic)
    // AND tiny chunk_bytes (4) forcing cross-chunk backward scans.
    let budget = SearchBudget {
        max_matches: 100,
        max_scan_bytes: 0,
        timeout_ms: u64::MAX,
        chunk_bytes: 4,
        overlap_bytes: 2,
        include_preview: false,
    };

    for mode in [BackingMode::Snapshot, BackingMode::Mmap, BackingMode::PagedPread] {
        let cfg = BackingConfig {
            mode,
            heap_snapshot_threshold: 0,
            ..BackingConfig::default()
        };
        let backing = FileBacking::open(&file, &cfg).unwrap();
        let mut handle = backing.read_handle();
        let res = stream_search_range(
            &mut handle,
            &file,
            "AA AA ??",
            opts,
            data.len() as u64,
            None,
            SearchDirection::Backward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        assert!(res.done);
        assert!(res.is_hex);
        assert!(!res.matches.is_empty());
        // Verify strictly non-overlapping sorted matches
        for pair in res.matches.windows(2) {
            assert!(
                pair[0].end <= pair[1].start,
                "overlapping backward matches in {mode:?}: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_stale_pins_auto_hex_history_and_tui_pagination_no_spam() {
    let dir = unique_temp_dir("stale_pins_tui");
    let file = dir.join("mut.bin");
    let mut initial = vec![b'A'; 128];
    initial[0x20..0x24].copy_from_slice(&[0x48, 0x8B, 0x11, 0xC3]);
    std::fs::write(&file, &initial).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine
        .open_slot_with_options(
            &file,
            None,
            Some(BackingMode::PagedPread),
            None,
            true,
        )
        .unwrap();
    let sid = engine.slots.focus_id().unwrap();

    // Pin region [0x10..0x50)
    engine
        .slots
        .pin_region(Some(sid), 0x10, 64, Some("hdr".to_string()))
        .unwrap();

    // Mutate file on disk (change size + bytes at 0x20 so fingerprint changes deterministically)
    let mut mutated = vec![b'B'; 160];
    mutated[0x20..0x24].copy_from_slice(&[0x48, 0x8B, 0x99, 0xC3]);
    std::fs::write(&file, &mutated).unwrap();

    // read_slot_context MUST bypass the stale pin and return fresh disk bytes + stale=true
    let ctx = engine
        .read_slot_context(Some(sid), Some(0x20), 4, 4, 1024)
        .unwrap();
    assert!(ctx.stale, "expected stale=true after external mutation");
    assert_eq!(ctx.after_bytes, vec![0x48, 0x8B, 0x99, 0xC3]);

    // Auto-mode masked hex search records mode == "hex" in slot search history
    let res = engine
        .stream_search_slot_range(
            Some(sid),
            "48 8b ?? c3",
            SearchQueryOptions {
                mode: QueryMode::Auto,
                literal: false,
                case_insensitive: None,
            },
            0,
            None,
            SearchDirection::Forward,
            SearchBudget::default(),
            &std::sync::Arc::new(AtomicBool::new(false)),
            None,
        )
        .unwrap();
    assert_eq!(res.matches.len(), 1);
    let (_, _, hist) = engine.slot_search_history(Some(sid), 10).unwrap();
    assert_eq!(hist[0].mode, "hex");

    // TUI history shrink safety: open SearchPrompt, Up into history, clear history, press Down -> no panic!
    let mut app = UIApp::with_plugin_manager(
        engine,
        TuiRuntimeConfig::default(),
        PluginManager::default(),
        Rect::new(0, 0, 100, 30),
    );
    app.dispatch_action(AppAction::Search).unwrap();
    for ch in "my_draft".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.search_input, "48 8b ?? c3");
    app.engine.clear_slot_search_history(None).unwrap();
    app.dispatch_action(AppAction::MoveCursorDown).unwrap();
    assert_eq!(app.search_input, "my_draft");

    // LoadMoreGrepMatches stages StartSearch with record_history: false (does not spam history)
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    app.engine.search_sync("48 8b ?? c3".to_string(), 0, 100, 4096).unwrap();
    let hist_before = app.engine.grep_state.history.len();
    app.handle_signal(
        hexing_unit::ui::AppSignal::LoadMoreGrepMatches(true),
        16,
        20,
    )
    .unwrap();
    assert!(matches!(
        app.pending_signal,
        Some(hexing_unit::ui::AppSignal::StartSearch {
            record_history: false,
            ..
        })
    ));
    assert_eq!(app.engine.grep_state.history.len(), hist_before);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_mcp_strict_schema_validation_from_cursor_and_read_context_clamp() {
    let dir = unique_temp_dir("mcp_strict_stage3a");
    let f1 = dir.join("strict.bin");
    let mut data = vec![b'X'; 512];
    data[0x10..0x14].copy_from_slice(&[0x48, 0x8B, 0xAA, 0xC3]);
    data[0x80..0x84].copy_from_slice(&[0x48, 0x8B, 0xBB, 0xC3]);
    std::fs::write(&f1, &data).unwrap();

    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, PluginManager::default());

    // 1. JSON-RPC non-object `arguments` rejected with JSONRPC_ERR_INVALID_PARAMS (-32602)
    let bad_args_resp = server.process_request(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "slot_info", "arguments": [1, 2, 3] }
    }));
    assert_eq!(bad_args_resp[0]["error"]["code"], -32602);

    // 2. Every core tool schema rejects unknown extra parameters (`additionalProperties: false`)
    for schema in server.tool_schemas() {
        let name = schema["name"].as_str().unwrap();
        let err = server.handle_tool_call(name, serde_json::json!({ "__unknown_extra_key": 1 }));
        assert!(
            matches!(err, Err(McpError::InvalidArgs(_))),
            "core tool '{name}' failed to reject unknown extra parameter"
        );
    }

    // Open file and test `from_cursor` + `end_offset` + validation rules
    server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": f1.to_string_lossy() }),
        )
        .unwrap();
    server
        .handle_tool_call("navigate_offset", serde_json::json!({ "offset": 0x40 }))
        .unwrap();

    // `from_cursor: true` + `start_offset` rejected
    assert!(matches!(
        server.handle_tool_call(
            "search",
            serde_json::json!({ "query": "48 8b", "mode": "hex", "from_cursor": true, "start_offset": 0 })
        ),
        Err(McpError::InvalidArgs(_))
    ));
    // `from_cursor: true` + `scope: "all_slots"` rejected
    assert!(matches!(
        server.handle_tool_call(
            "search",
            serde_json::json!({ "query": "48 8b", "mode": "hex", "from_cursor": true, "scope": "all_slots" })
        ),
        Err(McpError::InvalidArgs(_))
    ));
    // `from_cursor: true` + `end_offset` works (finds 0x80, skips 0x10)
    let fc_ok = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "query": "48 8b ?? c3",
                "mode": "hex",
                "case_insensitive": false,
                "from_cursor": true,
                "end_offset": 0x100
            }),
        )
        .unwrap();
    let v_fc = mcp_toon_value(&fc_ok);
    assert_eq!(v_fc["match_count"], 1);
    assert_eq!(v_fc["matches"][0]["offset"], 0x80);

    // `from_cursor: true` + `end_offset < cursor` in forward mode rejected cleanly
    assert!(matches!(
        server.handle_tool_call(
            "search",
            serde_json::json!({
                "query": "48 8b",
                "mode": "hex",
                "from_cursor": true,
                "direction": "forward",
                "end_offset": 0x10
            })
        ),
        Err(McpError::InvalidArgs(_))
    ));

    // `search_history` rejects `clear: true` combined with `limit`
    assert!(matches!(
        server.handle_tool_call(
            "search_history",
            serde_json::json!({ "clear": true, "limit": 5 })
        ),
        Err(McpError::InvalidArgs(_))
    ));

    // `read_context` proportionally clamps omitted defaults when max_read_bytes < 128
    server.mcp_config.max_read_bytes = 64;
    let clamped_rc = server
        .handle_tool_call("read_context", serde_json::json!({ "offset": 0x40 }))
        .unwrap();
    let v_clamped = mcp_toon_value(&clamped_rc);
    assert_eq!(v_clamped["before_len"], 32);
    assert_eq!(v_clamped["after_len"], 32);

    // Explicit value > max_read_bytes still rejected
    assert!(matches!(
        server.handle_tool_call(
            "read_context",
            serde_json::json!({ "offset": 0x40, "before_bytes": 65 })
        ),
        Err(McpError::InvalidArgs(_))
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_toon_empty_tables_and_agent_help_oracle() {
    // 1. render_agent_help(&[]) decodes cleanly with official TOON v4.4 decoder
    let help = hexing_unit::capabilities::render_agent_help(&[]);
    let decoded_help = decode_toon_str(&help);
    assert_eq!(decoded_help["plugin_tools"], serde_json::json!([]));

    // 2. CLI dump --format toon on empty file decodes with rows=[]
    let dir = unique_temp_dir("toon_empty");
    let empty_file = dir.join("empty.bin");
    std::fs::write(&empty_file, b"").unwrap();
    let mut dump_out = Vec::new();
    hexing_unit::cli::run_dump_command(
        &hexing_unit::cli::DumpArgs {
            file: empty_file.clone(),
            offset: "0".to_string(),
            length: None,
            view: "hex".to_string(),
            width: 16,
            format: OutputFormat::Toon,
        },
        &BackingConfig::default(),
        &PluginManager::default(),
        4096,
        &mut dump_out,
    )
    .unwrap();
    let decoded_dump = decode_toon_str(&String::from_utf8(dump_out).unwrap());
    assert_eq!(decoded_dump["rows"], serde_json::json!([]));

    // 3. CLI diff --format toon on identical files decodes with diffs=[]
    let mut diff_out = Vec::new();
    hexing_unit::cli::run_diff_command(
        &hexing_unit::cli::DiffArgs {
            file_a: empty_file.clone(),
            file_b: empty_file.clone(),
            offset_a: "0".to_string(),
            offset_b: "0".to_string(),
            length: None,
            max_diffs: 16,
            format: OutputFormat::Toon,
        },
        &BackingConfig::default(),
        &mut diff_out,
    )
    .unwrap();
    let decoded_diff = decode_toon_str(&String::from_utf8(diff_out).unwrap());
    assert_eq!(decoded_diff["diffs"], serde_json::json!([]));

    // 4. CLI context TOON/JSON emits `stale` field and decodes cleanly
    let mut ctx_out = Vec::new();
    run_context_command(
        &ContextArgs {
            file: empty_file,
            offset: "0".to_string(),
            before: "16".to_string(),
            after: "16".to_string(),
            format: OutputFormat::Toon,
        },
        &BackingConfig::default(),
        1024,
        &mut ctx_out,
    )
    .unwrap();
    let decoded_ctx = decode_toon_str(&String::from_utf8(ctx_out).unwrap());
    assert_eq!(decoded_ctx["stale"], false);

    let _ = std::fs::remove_dir_all(&dir);
}
