//! Stage 3B comprehensive integration, security, parity & interoperability test suite
//! for the `derived://` Transform & Carving Workbench across Core, MCP, CLI, and TUI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::Compression;
use hexing_unit::backing::{BackingConfig, BackingMode};
use hexing_unit::cli::OutputFormat;
use hexing_unit::cli_transform::{run_derive_command, DeriveArgs};
use hexing_unit::config::{AppAction, InputMode, TuiRuntimeConfig};
use hexing_unit::engine::FileEngine;
use hexing_unit::mcp::{McpError, McpServer};
use hexing_unit::plugin::PluginManager;
use hexing_unit::slots::SlotManager;
use hexing_unit::transform::{
    execute_pipeline, parse_hex_key, parse_step_spec, parse_tui_derive_input, DeriveSlotRequest,
    TransformStep, DEFAULT_DERIVED_MAX_INPUT_BYTES, DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
    MAX_GZIP_MEMBERS, MAX_TRANSFORM_STEPS, MAX_XOR_KEY_BYTES,
};
use hexing_unit::ui::UIApp;
use hexing_unit::ui_overlays::ActiveModal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use toon_format::decode_default;

static BUILD_INSPECTOR_ONCE: Once = Once::new();
static NEXT_TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hexing_stage3b_{}_{}_{}",
        label,
        std::process::id(),
        seq
    ));
    let _ = std::fs::remove_dir_all(&dir);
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

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zlib_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn deflate_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn xor_bytes(data: &[u8], key: &[u8]) -> Vec<u8> {
    data.iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % key.len()])
        .collect()
}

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

    BUILD_INSPECTOR_ONCE.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "hexing-plugin-file-inspector"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build hexing-plugin-file-inspector");
        assert!(status.success(), "building file_inspector plugin failed");
    });
    assert!(so_path.exists(), "plugin missing at {:?}", so_path);

    let isolated = unique_temp_dir("so_dir");
    std::fs::copy(&so_path, isolated.join(so_name)).unwrap();
    isolated
}

fn render_app_text(app: &mut UIApp, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            app.render_view(f);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn test_all_transform_ops_pipelines_and_chained_derived_slots() {
    let plain = b"Hello_Reverse_Engineering_3B!\x00\xff\x7f";

    // 1. Slice
    let out = execute_pipeline(plain.to_vec(), &[TransformStep::Slice], 4096, false).unwrap();
    assert_eq!(out, plain);

    // 2. XOR (hex & utf8 repeating)
    let xored = xor_bytes(plain, &[0xde, 0xad, 0xbe, 0xef]);
    let out = execute_pipeline(
        xored,
        &[TransformStep::Xor {
            key: parse_hex_key("0xde ad be ef").unwrap(),
        }],
        4096,
        false,
    )
    .unwrap();
    assert_eq!(out, plain);

    let xored_utf8 = xor_bytes(plain, b"k3y!");
    let step_utf8 = parse_step_spec("xor-utf8:k3y!").unwrap();
    assert_eq!(
        execute_pipeline(xored_utf8, &[step_utf8], 4096, false).unwrap(),
        plain
    );

    // 3. Rot (byte +/- wrap & ascii Caesar +/- wrap preserving non-alpha)
    let rot_byte = execute_pipeline(
        vec![0x00, 0xFE, 0xFF, 0x10],
        &[TransformStep::Rot {
            shift: 3,
            ascii_only: false,
        }],
        4096,
        false,
    )
    .unwrap();
    assert_eq!(rot_byte, vec![0x03, 0x01, 0x02, 0x13]);
    let rot_back = execute_pipeline(
        rot_byte,
        &[TransformStep::Rot {
            shift: -3,
            ascii_only: false,
        }],
        4096,
        false,
    )
    .unwrap();
    assert_eq!(rot_back, vec![0x00, 0xFE, 0xFF, 0x10]);

    let rot13 = execute_pipeline(
        b"AbZ-09!z".to_vec(),
        &[TransformStep::Rot {
            shift: 13,
            ascii_only: true,
        }],
        4096,
        false,
    )
    .unwrap();
    assert_eq!(rot13, b"NoM-09!m");
    let rot13_neg = execute_pipeline(
        rot13,
        &[TransformStep::Rot {
            shift: -13,
            ascii_only: true,
        }],
        4096,
        false,
    )
    .unwrap();
    assert_eq!(rot13_neg, b"AbZ-09!z");

    // 4. Rol / Ror (all valid shifts 1..=7)
    for bits in 1..=7u8 {
        let rotated = execute_pipeline(
            vec![0x81, 0x5A, 0x0F],
            &[TransformStep::Rol { bits }],
            4096,
            false,
        )
        .unwrap();
        let restored =
            execute_pipeline(rotated, &[TransformStep::Ror { bits }], 4096, false).unwrap();
        assert_eq!(restored, vec![0x81, 0x5A, 0x0F]);
    }

    // 5. Zlib + trailing garbage tolerance
    let mut z = zlib_bytes(plain);
    z.extend_from_slice(b"TRAILING_UNRELATED_BYTES");
    assert_eq!(
        execute_pipeline(z, &[TransformStep::Zlib], 4096, false).unwrap(),
        plain
    );

    // 6. Gzip: single, concatenated multi-member, and trailing non-gzip garbage
    let mut g = gzip_bytes(b"part1-");
    g.extend_from_slice(&gzip_bytes(b"part2-done"));
    g.extend_from_slice(b"NOT_GZIP_TAIL");
    assert_eq!(
        execute_pipeline(g, &[TransformStep::Gzip], 4096, false).unwrap(),
        b"part1-part2-done"
    );

    // 7. Raw deflate + trailing garbage
    let mut d = deflate_bytes(plain);
    d.extend_from_slice(b"\xde\xad\xbe\xef");
    assert_eq!(
        execute_pipeline(d, &[TransformStep::Deflate], 4096, false).unwrap(),
        plain
    );

    // 8. Base64: std, unpadded, whitespace-ignored, url-safe, strict
    let b64_std = STANDARD.encode(plain);
    let b64_ws = format!("  {}\n\t ", b64_std);
    assert_eq!(
        execute_pipeline(
            b64_ws.as_bytes().to_vec(),
            &[TransformStep::Base64 {
                url_safe: false,
                ignore_whitespace: true,
            }],
            4096,
            false,
        )
        .unwrap(),
        plain
    );
    assert!(execute_pipeline(
        b64_ws.as_bytes().to_vec(),
        &[TransformStep::Base64 {
            url_safe: false,
            ignore_whitespace: false,
        }],
        4096,
        false,
    )
    .is_err());
    assert_eq!(
        execute_pipeline(
            STANDARD_NO_PAD.encode(plain).into_bytes(),
            &[TransformStep::Base64 {
                url_safe: false,
                ignore_whitespace: false,
            }],
            4096,
            false,
        )
        .unwrap(),
        plain
    );
    let url_sample = b"\xfb\xff\xfe\x3f\x7e";
    assert_eq!(
        execute_pipeline(
            URL_SAFE.encode(url_sample).into_bytes(),
            &[TransformStep::Base64 {
                url_safe: true,
                ignore_whitespace: true,
            }],
            4096,
            false,
        )
        .unwrap(),
        url_sample
    );
    assert_eq!(
        execute_pipeline(
            URL_SAFE_NO_PAD.encode(url_sample).into_bytes(),
            &[TransformStep::Base64 {
                url_safe: true,
                ignore_whitespace: false,
            }],
            4096,
            false,
        )
        .unwrap(),
        url_sample
    );

    // 9. HexDecode with spaces, colons, commas
    assert_eq!(
        execute_pipeline(
            b"7f:45,4c 46\n02\t01".to_vec(),
            &[TransformStep::HexDecode],
            4096,
            false,
        )
        .unwrap(),
        vec![0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01]
    );
    assert!(execute_pipeline(b"abc".to_vec(), &[TransformStep::HexDecode], 4096, false).is_err());
    assert!(execute_pipeline(b"zzzz".to_vec(), &[TransformStep::HexDecode], 4096, false).is_err());

    // 10. Multi-step pipeline & chained derived -> derived in FileEngine
    let dir = unique_temp_dir("pipeline_chain");
    let host = dir.join("carrier.bin");
    let secret = b"STAGE2_PAYLOAD_SECRET_OK";
    let step1_xor = xor_bytes(secret, &[0x5a, 0xa5]);
    let step2_gz = gzip_bytes(&step1_xor);
    let step3_b64 = STANDARD.encode(&step2_gz);
    let mut disk_blob = b"HEADER_16_BYTES!".to_vec();
    disk_blob.extend_from_slice(step3_b64.as_bytes());
    disk_blob.extend_from_slice(b"FOOTER");
    std::fs::write(&host, &disk_blob).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&host).unwrap();
    let s1 = engine.slots.focus_id().unwrap();

    // Single-call 3-step pipeline: base64 | gzip | xor:5aa5
    let d1 = engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s1),
            offset: 16,
            length: Some(step3_b64.len() as u64),
            steps: vec![
                TransformStep::Base64 {
                    url_safe: false,
                    ignore_whitespace: true,
                },
                TransformStep::Gzip,
                TransformStep::Xor {
                    key: vec![0x5a, 0xa5],
                },
            ],
            label: Some("stage2".to_string()),
            focus: true,
            max_output_bytes: DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
        })
        .unwrap();
    assert_eq!(d1.source_slot_id, s1);
    assert_eq!(d1.output_bytes, secret.len());
    assert_eq!(d1.producer, "base64|gzip|xor(hex:5aa5)");
    assert_eq!(d1.uri, format!("derived://{}/stage2", d1.opened.slot_id));
    let d1_bytes = engine
        .read_slot_slice(Some(d1.opened.slot_id), 0, 64, 4096)
        .unwrap()
        .bytes;
    assert_eq!(d1_bytes, secret);

    // Chained derived -> derived (slice last 9 bytes of d1 and ROT-13 ASCII)
    let d2 = engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(d1.opened.slot_id),
            offset: 15,
            length: Some(9),
            steps: vec![TransformStep::Rot {
                shift: 13,
                ascii_only: true,
            }],
            label: Some("chained".to_string()),
            focus: false,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert_eq!(d2.source_slot_id, d1.opened.slot_id);
    assert_eq!(d2.source_start, 15);
    assert_eq!(d2.source_end, 24);
    let d2_bytes = engine
        .read_slot_slice(Some(d2.opened.slot_id), 0, 64, 4096)
        .unwrap()
        .bytes;
    assert_eq!(d2_bytes, b"FRPERG_BX");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_security_zip_bombs_bounds_and_dos_defenses() {
    // 1. Zip bombs across gzip, zlib, deflate
    let big_zeros = vec![0u8; 256 * 1024];
    let gz_bomb = gzip_bytes(&big_zeros);
    let zl_bomb = zlib_bytes(&big_zeros);
    let df_bomb = deflate_bytes(&big_zeros);
    assert!(gz_bomb.len() < 2048);

    let err_gz = execute_pipeline(gz_bomb, &[TransformStep::Gzip], 4096, false).unwrap_err();
    assert!(err_gz.to_string().contains("max_output_bytes"));
    let err_zl = execute_pipeline(zl_bomb, &[TransformStep::Zlib], 4096, false).unwrap_err();
    assert!(err_zl.to_string().contains("max_output_bytes"));
    let err_df = execute_pipeline(df_bomb, &[TransformStep::Deflate], 4096, false).unwrap_err();
    assert!(err_df.to_string().contains("max_output_bytes"));

    // 2. Empty input decompression rejection
    assert!(execute_pipeline(Vec::new(), &[TransformStep::Gzip], 4096, false).is_err());
    assert!(execute_pipeline(Vec::new(), &[TransformStep::Zlib], 4096, false).is_err());
    assert!(execute_pipeline(Vec::new(), &[TransformStep::Deflate], 4096, false).is_err());

    // 3. MAX_GZIP_MEMBERS + 1 empty-member DoS bomb
    let empty_gz = gzip_bytes(&[]);
    let mut member_bomb = Vec::with_capacity(empty_gz.len() * (MAX_GZIP_MEMBERS + 1));
    for _ in 0..=MAX_GZIP_MEMBERS {
        member_bomb.extend_from_slice(&empty_gz);
    }
    let err_members = execute_pipeline(member_bomb, &[TransformStep::Gzip], 4096, false).unwrap_err();
    assert!(err_members.to_string().contains("maximum"));

    // 4. Corrupt CRC32 at EXACT max_output_bytes boundary MUST still fail (no early stop!)
    let exact_payload = vec![0x42u8; 1024];
    let mut bad_crc_gz = gzip_bytes(&exact_payload);
    let len = bad_crc_gz.len();
    bad_crc_gz[len - 6] ^= 0xFF; // flip byte inside trailing CRC32
    assert!(execute_pipeline(bad_crc_gz, &[TransformStep::Gzip], 1024, false).is_err());

    // 5. Truncated stream fails
    let mut trunc_zl = zlib_bytes(b"hello world repeated repeated repeated");
    trunc_zl.truncate(trunc_zl.len() / 2);
    assert!(execute_pipeline(trunc_zl, &[TransformStep::Zlib], 4096, false).is_err());

    // 6. max_output_bytes enforced on non-decompress steps & 0 rejected
    assert!(execute_pipeline(vec![0u8; 32], &[TransformStep::Slice], 16, false).is_err());
    assert!(execute_pipeline(vec![0u8; 4], &[TransformStep::Slice], 0, false).is_err());

    // 7. MAX_TRANSFORM_STEPS + 1 rejected
    let too_many_steps = vec![TransformStep::Slice; MAX_TRANSFORM_STEPS + 1];
    assert!(execute_pipeline(vec![1, 2, 3], &too_many_steps, 4096, false).is_err());

    // 8. MAX_XOR_KEY_BYTES + 1 & key_hex edge cases
    let too_long_hex = "aa".repeat(MAX_XOR_KEY_BYTES + 1);
    assert!(parse_hex_key(&too_long_hex).is_err());
    for bad_hex in ["", "   ", "0x", "0x0x41", "0X0x41", "abc", "4g", "41é"] {
        assert!(parse_hex_key(bad_hex).is_err(), "expected err for {bad_hex}");
    }

    // 9. Omitted length on >16 MiB file rejected without silent truncation
    let dir = unique_temp_dir("bounds");
    let big_file = dir.join("big_17m.bin");
    {
        let f = std::fs::File::create(&big_file).unwrap();
        f.set_len((DEFAULT_DERIVED_MAX_INPUT_BYTES + 4096) as u64)
            .unwrap();
    }
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&big_file).unwrap();
    let s_big = engine.slots.focus_id().unwrap();
    let err_omit = engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s_big),
            offset: 0,
            length: None,
            steps: vec![TransformStep::Slice],
            label: None,
            focus: true,
            max_output_bytes: DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
        })
        .unwrap_err();
    assert!(err_omit.to_string().contains("specify explicit length"));

    // 10. RAM budget cap reports "Memory budget exceeded" (capped_by_ram_budget)
    let small_file = dir.join("small.bin");
    std::fs::write(&small_file, vec![0xAAu8; 4096]).unwrap();
    let mut tight_engine = FileEngine::new(dir.clone(), 4096);
    tight_engine.backing_config.mode = BackingMode::PagedPread;
    tight_engine.slots = SlotManager::new(4, 512); // smaller than 4096 output!
    tight_engine.slots.set_auto_budget(false);
    tight_engine.open_file(&small_file).unwrap();
    let s_small = tight_engine.slots.focus_id().unwrap();
    let err_ram = tight_engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s_small),
            offset: 0,
            length: Some(4096),
            steps: vec![TransformStep::Slice],
            label: None,
            focus: true,
            max_output_bytes: 16384,
        })
        .unwrap_err();
    assert!(
        err_ram.to_string().contains("Memory budget exceeded"),
        "unexpected error: {err_ram}"
    );

    // 11. max_open_slots pre-flight rejection when all slots are non-evictable (1 slot = Focus)
    let mut one_engine = FileEngine::new(dir.clone(), 4096);
    one_engine.backing_config.mode = BackingMode::PagedPread;
    one_engine.slots = SlotManager::new(1, 1024 * 1024);
    one_engine.slots.set_auto_budget(false);
    one_engine.open_file(&small_file).unwrap();
    let s_only = one_engine.slots.focus_id().unwrap();
    let err_cap = one_engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s_only),
            offset: 0,
            length: Some(16),
            steps: vec![TransformStep::Slice],
            label: None,
            focus: false, // ambient cannot evict Focus when max_open_slots == 1
            max_output_bytes: 1024,
        })
        .unwrap_err();
    assert!(
        err_cap.to_string().contains("Maximum open slots"),
        "unexpected cap error: {err_cap}"
    );

    // 12. Dot-only labels ("." / "..") -> "stream" and Bidi/control XOR-UTF8 -> pure hex producer
    let mut clean_engine = FileEngine::new(dir.clone(), 4096);
    clean_engine.open_file(&small_file).unwrap();
    let s_clean = clean_engine.slots.focus_id().unwrap();
    let d_dot = clean_engine
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s_clean),
            offset: 0,
            length: Some(16),
            steps: vec![TransformStep::Xor {
                key: "\u{202E}bad\n\x1b[31m".as_bytes().to_vec(),
            }],
            label: Some("..".to_string()),
            focus: true,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert!(d_dot.uri.ends_with("/stream"), "got uri: {}", d_dot.uri);
    assert!(d_dot.producer.starts_with("xor(hex:"));
    assert!(d_dot.producer.is_ascii());
    assert!(!d_dot.producer.contains('\n'));
    assert!(!d_dot.producer.contains('\x1b'));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_stale_source_semantics_for_paged_mmap_and_heap_snapshot() {
    let dir = unique_temp_dir("stale_source");

    // 1. PagedPread: disk mutation sets stale_source=true AND serves FRESH bytes
    let f_paged = dir.join("paged.bin");
    std::fs::write(&f_paged, b"AAAAAAAAAAAAAAAA").unwrap();
    let mut eng_paged = FileEngine::new(dir.clone(), 4096);
    eng_paged.backing_config.mode = BackingMode::PagedPread;
    eng_paged.open_file(&f_paged).unwrap();
    let sp = eng_paged.slots.focus_id().unwrap();
    // Mutate file with different size so fingerprint deterministically changes
    std::fs::write(&f_paged, b"BBBBBBBBBBBBBBBBCCCC").unwrap();
    let dp = eng_paged
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(sp),
            offset: 0,
            length: Some(16),
            steps: vec![TransformStep::Slice],
            label: Some("paged_stale".to_string()),
            focus: false,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert!(dp.stale_source, "PagedPread mutation must flag stale_source");
    let got_p = eng_paged
        .read_slot_slice(Some(dp.opened.slot_id), 0, 32, 4096)
        .unwrap()
        .bytes;
    assert_eq!(got_p, b"BBBBBBBBBBBBBBBB");

    // 2. HeapSnapshot: disk mutation sets stale_source=true AND serves FROZEN snapshot bytes
    let f_snap = dir.join("snap.bin");
    std::fs::write(&f_snap, b"ORIGINAL_SNAP_16").unwrap();
    let mut eng_snap = FileEngine::new(dir.clone(), 4096);
    eng_snap.backing_config.mode = BackingMode::Snapshot;
    eng_snap.open_file(&f_snap).unwrap();
    let ss = eng_snap.slots.focus_id().unwrap();
    std::fs::write(&f_snap, b"MUTATED_ON_DISK_LONGER").unwrap();
    let ds = eng_snap
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(ss),
            offset: 0,
            length: Some(16),
            steps: vec![TransformStep::Slice],
            label: Some("snap_mut".to_string()),
            focus: false,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert!(
        ds.stale_source,
        "HeapSnapshot disk mutation must flag stale_source"
    );
    let got_s = eng_snap
        .read_slot_slice(Some(ds.opened.slot_id), 0, 32, 4096)
        .unwrap()
        .bytes;
    assert_eq!(got_s, b"ORIGINAL_SNAP_16");

    // 3. HeapSnapshot: deleting source file on disk ALSO flags stale_source=true & serves frozen bytes!
    let f_del = dir.join("snap_del.bin");
    std::fs::write(&f_del, b"DELETED_SNAP_BUF").unwrap();
    let s_del = eng_snap
        .open_slot_with_options(&f_del, None, None, None, false)
        .unwrap()
        .slot_id;
    std::fs::remove_file(&f_del).unwrap();
    let d_del = eng_snap
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s_del),
            offset: 0,
            length: Some(16),
            steps: vec![TransformStep::Slice],
            label: Some("snap_del".to_string()),
            focus: false,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert!(
        d_del.stale_source,
        "HeapSnapshot deleted source file must flag stale_source"
    );
    let got_del = eng_snap
        .read_slot_slice(Some(d_del.opened.slot_id), 0, 32, 4096)
        .unwrap()
        .bytes;
    assert_eq!(got_del, b"DELETED_SNAP_BUF");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_zero_byte_derived_slot_across_views_search_plugins_and_mcp_viewport() {
    let dir = unique_temp_dir("zero_byte");
    let so_dir = ensure_file_inspector_so_dir();
    let file = dir.join("empty_gz.bin");
    let empty_gz = gzip_bytes(&[]);
    std::fs::write(&file, &empty_gz).unwrap();

    let mut pm = PluginManager::default();
    pm.scan_plugin_dir(&so_dir);
    assert!(pm.get_native_plugin("plugin.file_inspector").is_some());
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&file).unwrap();
    let mut server = McpServer::new(engine, pm);

    // Derive 0-byte slot via gzip of empty payload with include_viewport: true
    let resp = server
        .handle_tool_call(
            "derive_slot",
            serde_json::json!({
                "op": "gzip",
                "label": "empty_out",
                "include_viewport": true,
                "cols": 16,
                "rows": 4
            }),
        )
        .unwrap();
    let decoded = mcp_toon_value(&resp);
    assert_eq!(decoded["status"], "ok");
    assert_eq!(decoded["output_bytes"], 0);
    assert_eq!(decoded["preview_hex"], "");
    assert_eq!(decoded["preview_ascii"], "");
    assert_eq!(decoded["preview_truncated"], false);
    assert_eq!(decoded["viewport"]["length"], 0);
    assert_eq!(decoded["viewport"]["rows"].as_array().unwrap().len(), 0);

    // Switch to PlainText on 0-byte derived slot -> valid empty TOON viewport
    let pt = server
        .handle_tool_call(
            "set_view_mode",
            serde_json::json!({ "view_id": "core.plain_text" }),
        )
        .unwrap();
    assert_eq!(mcp_toon_value(&pt)["status"], "ok");
    let nav = server
        .handle_tool_call(
            "navigate_offset",
            serde_json::json!({ "offset": 0, "cols": 80, "rows": 4, "include_viewport": true }),
        )
        .unwrap();
    let nav_toon = mcp_toon_value(&nav);
    assert_eq!(nav_toon["viewport"]["length"], 0);
    assert_eq!(nav_toon["viewport"]["rows"].as_array().unwrap().len(), 0);

    // Search on 0-byte derived slot succeeds cleanly with 0 matches
    let search_resp = server
        .handle_tool_call("search", serde_json::json!({ "query": "41 42", "mode": "hex" }))
        .unwrap();
    let s_val = mcp_toon_value(&search_resp);
    assert_eq!(s_val["matches"].as_array().unwrap().len(), 0);

    // Real C-ABI file_inspector plugin tool handles 0-byte derived slot safely
    let plug_resp = server
        .handle_tool_call("plugin_file_inspector__inspect", serde_json::json!({}))
        .unwrap();
    let p_val = mcp_toon_value(&plug_resp);
    assert!(p_val.get("format").is_some(), "expected format field from inspector: {p_val}");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&so_dir);
}

#[test]
fn test_mcp_derive_slot_strict_schema_error_codes_and_toon_oracle() {
    let dir = unique_temp_dir("mcp_strict");
    let file = dir.join("sample.bin");
    std::fs::write(&file, b"0123456789ABCDEFhello_world_test").unwrap();

    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, PluginManager::default());

    // No open slot -> ExecutionFailed (NOT InvalidArgs)
    let no_slot = server
        .handle_tool_call("derive_slot", serde_json::json!({ "op": "slice" }))
        .unwrap_err();
    assert!(matches!(no_slot, McpError::ExecutionFailed(_)));

    // Open file via MCP
    server
        .handle_tool_call(
            "open_file",
            serde_json::json!({ "path": file.to_string_lossy() }),
        )
        .unwrap();

    // All static schema/validation failures MUST be McpError::InvalidArgs (-32602)
    let invalid_cases = [
        serde_json::json!({ "unknown_top_key": 1 }),
        serde_json::json!({ "op": "slice", "steps": [{ "op": "slice" }] }),
        serde_json::json!({ "from_cursor": true, "offset": 4 }),
        serde_json::json!({ "key_hex": "aa" }), // orphan without op
        serde_json::json!({ "steps": [{ "op": "slice" }], "key_hex": "aa" }),
        serde_json::json!({ "steps": [{ "op": "slice", "bogus": 1 }] }),
        serde_json::json!({ "op": "xor", "key_hex": "aa", "key_utf8": "a" }),
        serde_json::json!({ "op": "xor" }), // missing key
        serde_json::json!({ "op": "xor", "shift": 1, "key_hex": "aa" }),
        serde_json::json!({ "op": "rot" }), // missing shift
        serde_json::json!({ "op": "rot", "shift": 1, "rot_mode": "invalid" }),
        serde_json::json!({ "op": "rol", "bits": 0 }),
        serde_json::json!({ "op": "ror", "bits": 8 }),
        serde_json::json!({ "op": "slice", "length": 0 }),
        serde_json::json!({ "op": "slice", "max_output_bytes": 0 }),
        serde_json::json!({ "op": "slice", "label": "x".repeat(200) }),
        serde_json::json!({ "steps": [] }),
    ];
    for (idx, bad_args) in invalid_cases.iter().enumerate() {
        let err = server
            .handle_tool_call("derive_slot", bad_args.clone())
            .unwrap_err();
        assert!(
            matches!(err, McpError::InvalidArgs(_)),
            "case {idx} ({bad_args}) should be InvalidArgs, got: {err:?}"
        );
    }

    // Runtime execution errors MUST be McpError::ExecutionFailed
    let runtime_cases = [
        serde_json::json!({ "slot_id": "s999", "op": "slice" }),
        serde_json::json!({ "offset": 99999, "op": "slice" }),
        serde_json::json!({ "op": "gzip" }), // not gzip bytes
        serde_json::json!({ "op": "slice", "length": 32, "max_output_bytes": 4 }),
    ];
    for (idx, bad_args) in runtime_cases.iter().enumerate() {
        let err = server
            .handle_tool_call("derive_slot", bad_args.clone())
            .unwrap_err();
        assert!(
            matches!(err, McpError::ExecutionFailed(_)),
            "runtime case {idx} should be ExecutionFailed, got: {err:?}"
        );
    }

    // Navigate cursor to 16, then derive with from_cursor: true + include_viewport: true
    server
        .handle_tool_call("navigate_offset", serde_json::json!({ "offset": 16 }))
        .unwrap();
    let ok = server
        .handle_tool_call(
            "derive_slot",
            serde_json::json!({
                "from_cursor": true,
                "length": 11,
                "steps": [{ "op": "rot", "shift": 13, "rot_mode": "ascii" }],
                "label": "rot_demo",
                "include_viewport": true,
                "cols": 16,
                "rows": 2
            }),
        )
        .unwrap();
    let val = mcp_toon_value(&ok);
    assert_eq!(val["status"], "ok");
    assert_eq!(val["is_derived"], true);
    assert_eq!(val["backing"], "snapshot");
    assert_eq!(val["source_start"], 16);
    assert_eq!(val["source_end"], 27);
    assert_eq!(val["input_bytes"], 11);
    assert_eq!(val["output_bytes"], 11);
    assert_eq!(val["preview_ascii"], "uryyb_jbeyq");
    assert_eq!(val["preview_truncated"], false);
    assert_eq!(val["evicted_slots"].as_array().unwrap().len(), 0);
    assert_eq!(val["viewport"]["length"], 11);

    // Also test derive_slot WITHOUT include_viewport & focus: false (ambient)
    let amb = server
        .handle_tool_call(
            "derive_slot",
            serde_json::json!({
                "slot_id": "s1",
                "offset": 0,
                "length": 16,
                "focus": false,
                "label": "amb_slice"
            }),
        )
        .unwrap();
    let amb_val = mcp_toon_value(&amb);
    assert_eq!(amb_val["focused"], false);
    assert!(amb_val.get("viewport").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_full_interoperability_matrix_on_derived_slot_including_real_so_plugin() {
    let dir = unique_temp_dir("full_interop");
    let so_dir = ensure_file_inspector_so_dir();

    // Build a realistic synthetic ELF64 payload, XOR it with 0x5A, gzip it, base64 encode it,
    // and embed it inside a larger binary carrier at offset 0x20.
    let mut elf = vec![0u8; 256];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // ELF64
    elf[5] = 1; // little-endian
    elf[6] = 1; // version
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86_64
    elf[0x40..0x46].copy_from_slice(&[0x48, 0x8b, 0x05, 0x11, 0x22, 0xc3]);

    let encoded = STANDARD.encode(gzip_bytes(&xor_bytes(&elf, &[0x5a])));
    let mut carrier = vec![0x90u8; 0x20];
    carrier.extend_from_slice(encoded.as_bytes());
    carrier.extend_from_slice(b"END_MARKER");
    let carrier_path = dir.join("dropper.bin");
    std::fs::write(&carrier_path, &carrier).unwrap();

    let mut pm = PluginManager::default();
    pm.scan_plugin_dir(&so_dir);
    assert!(pm.get_native_plugin("plugin.file_inspector").is_some());
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&carrier_path).unwrap();
    let mut server = McpServer::new(engine, pm);

    // 1. Derive carved ELF slot via multi-step pipeline
    let drv = server
        .handle_tool_call(
            "derive_slot",
            serde_json::json!({
                "offset": "0x20",
                "length": encoded.len(),
                "steps": [
                    { "op": "base64" },
                    { "op": "gzip" },
                    { "op": "xor", "key_hex": "5a" }
                ],
                "label": "carved_elf",
                "focus": true
            }),
        )
        .unwrap();
    let drv_val = mcp_toon_value(&drv);
    let derived_id = drv_val["slot_id"].as_str().unwrap().to_string();
    assert_eq!(drv_val["output_bytes"], 256);
    assert!(drv_val["preview_hex"].as_str().unwrap().starts_with("7f454c46"));

    // 2. Masked-hex search with context_bytes on derived:// slot
    let search_resp = server
        .handle_tool_call(
            "search",
            serde_json::json!({
                "slot_id": derived_id,
                "query": "48 8b ?? 11 ?? c3",
                "mode": "hex",
                "context_bytes": 8
            }),
        )
        .unwrap();
    let search_val = mcp_toon_value(&search_resp);
    assert_eq!(search_val["matches"].as_array().unwrap().len(), 1);
    assert_eq!(search_val["matches"][0]["offset"], 64);

    // 3. read_context on derived:// slot
    let ctx_resp = server
        .handle_tool_call(
            "read_context",
            serde_json::json!({ "slot_id": derived_id, "offset": "0x40", "before_bytes": 4, "after_bytes": 8 }),
        )
        .unwrap();
    let ctx_val = mcp_toon_value(&ctx_resp);
    assert!(ctx_val["after_hex"].as_str().unwrap().contains("488b051122c3"));

    // 4. search_history on derived:// slot
    let hist_resp = server
        .handle_tool_call("search_history", serde_json::json!({ "slot_id": derived_id }))
        .unwrap();
    let hist_val = mcp_toon_value(&hist_resp);
    assert_eq!(hist_val["entries"].as_array().unwrap().len(), 1);

    // 5. compare_slots (derived vs carrier s1)
    let cmp_resp = server
        .handle_tool_call(
            "compare_slots",
            serde_json::json!({ "slot_a": "s1", "slot_b": derived_id }),
        )
        .unwrap();
    let cmp_val = mcp_toon_value(&cmp_resp);
    assert!(!cmp_val["diffs"].as_array().unwrap().is_empty());

    // 6. pin_region on derived:// slot
    let pin_resp = server
        .handle_tool_call(
            "pin_region",
            serde_json::json!({ "slot_id": derived_id, "offset": 0, "len": 64, "label": "elf_hdr" }),
        )
        .unwrap();
    assert_eq!(mcp_toon_value(&pin_resp)["status"], "ok");

    // 7. Real compiled C-ABI file_inspector plugin tool recognizes ELF inside derived:// slot!
    let plug_resp = server
        .handle_tool_call(
            "plugin_file_inspector__inspect",
            serde_json::json!({ "slot_id": derived_id }),
        )
        .unwrap();
    let plug_text = plug_resp["content"][0]["text"].as_str().unwrap();
    let plug_val = decode_toon_str(plug_text);
    assert!(plug_val["format"].as_str().unwrap().contains("ELF"), "got format: {plug_val}");
    assert!(
        plug_text.contains("ELF"),
        "file_inspector should detect ELF magic on derived:// slot, got:\n{plug_text}"
    );

    // 8. set_view_mode to plugin view, then back to hex
    let vm = server
        .handle_tool_call(
            "set_view_mode",
            serde_json::json!({ "view_id": "plugin.file_inspector" }),
        )
        .unwrap();
    assert_eq!(mcp_toon_value(&vm)["status"], "ok");

    // 9. slot_info provenance + list_slots + close_slot
    let info = server
        .handle_tool_call("slot_info", serde_json::json!({ "slot_id": derived_id }))
        .unwrap();
    let info_val = mcp_toon_value(&info);
    assert_eq!(info_val["is_derived"], true);
    assert_eq!(info_val["origin"]["source_slot"], "s1");
    assert_eq!(info_val["origin"]["producer"], "base64|gzip|xor(hex:5a)");

    let list = server
        .handle_tool_call("list_slots", serde_json::json!({}))
        .unwrap();
    assert_eq!(mcp_toon_value(&list)["slots"].as_array().unwrap().len(), 2);

    let close = server
        .handle_tool_call("close_slot", serde_json::json!({ "slot_id": derived_id }))
        .unwrap();
    assert_eq!(mcp_toon_value(&close)["status"], "ok");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&so_dir);
}

#[test]
fn test_cli_derive_subcommand_formats_raw_atomic_out_symlink_and_exit_codes() {
    let dir = unique_temp_dir("cli_derive");
    let src = dir.join("payload.bin");
    let plain = b"CLI_DERIVE_OK_BYTES!";
    let encoded = STANDARD.encode(gzip_bytes(&xor_bytes(plain, &[0x33])));
    std::fs::write(&src, encoded.as_bytes()).unwrap();

    let cfg = BackingConfig::default();

    // 1. Human, TOON (oracle verified), JSON, and --raw in-process
    let mut out_human = Vec::new();
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: None,
            force: false,
            raw: false,
            format: Some(OutputFormat::Human),
        },
        &cfg,
        &mut out_human,
    )
    .unwrap();
    assert!(String::from_utf8(out_human)
        .unwrap()
        .contains("base64|gzip|xor(hex:33)"));

    let mut out_toon = Vec::new();
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: None,
            force: false,
            raw: false,
            format: Some(OutputFormat::Toon),
        },
        &cfg,
        &mut out_toon,
    )
    .unwrap();
    let toon_val = decode_toon_str(&String::from_utf8(out_toon).unwrap());
    assert_eq!(toon_val["status"], "ok");
    assert_eq!(toon_val["output_bytes"], plain.len() as u64);
    assert_eq!(toon_val["preview_ascii"], "CLI_DERIVE_OK_BYTES!");

    let mut out_json = Vec::new();
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: None,
            force: false,
            raw: false,
            format: Some(OutputFormat::Json),
        },
        &cfg,
        &mut out_json,
    )
    .unwrap();
    let json_val: serde_json::Value = serde_json::from_slice(&out_json).unwrap();
    assert_eq!(json_val["output_bytes"], plain.len() as u64);

    let mut out_raw = Vec::new();
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: None,
            force: false,
            raw: true,
            format: None,
        },
        &cfg,
        &mut out_raw,
    )
    .unwrap();
    assert_eq!(out_raw, plain);

    // 2. Atomic --out: create, refuse overwrite without --force, overwrite with --force, reject symlink & dir
    let dest = dir.join("out.bin");
    let mut meta = Vec::new();
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: Some(dest.clone()),
            force: false,
            raw: false,
            format: Some(OutputFormat::Toon),
        },
        &cfg,
        &mut meta,
    )
    .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), plain);

    // Overwrite without --force fails
    assert!(run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: Some(dest.clone()),
            force: false,
            raw: false,
            format: Some(OutputFormat::Human),
        },
        &cfg,
        &mut Vec::new(),
    )
    .is_err());

    // Overwrite with --force succeeds atomically
    run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["base64".into(), "gzip".into(), "xor:33".into()],
            max_output: Some("16MiB".to_string()),
            out: Some(dest.clone()),
            force: true,
            raw: false,
            format: Some(OutputFormat::Human),
        },
        &cfg,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), plain);

    // Self-overwrite (--out == <FILE> with --force) works cleanly without corrupting input!
    let self_file = dir.join("self_overwrite.bin");
    std::fs::write(&self_file, xor_bytes(b"IN_PLACE_SAFE", &[0x77])).unwrap();
    run_derive_command(
        &DeriveArgs {
            file: self_file.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["xor:77".into()],
            max_output: Some("16MiB".to_string()),
            out: Some(self_file.clone()),
            force: true,
            raw: false,
            format: Some(OutputFormat::Human),
        },
        &cfg,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(std::fs::read(&self_file).unwrap(), b"IN_PLACE_SAFE");

    // Reject directory
    assert!(run_derive_command(
        &DeriveArgs {
            file: src.clone(),
            offset: "0".to_string(),
            length: None,
            steps: vec!["slice".into()],
            max_output: Some("16MiB".to_string()),
            out: Some(dir.clone()),
            force: true,
            raw: false,
            format: Some(OutputFormat::Human),
        },
        &cfg,
        &mut Vec::new(),
    )
    .is_err());

    // Reject symlink even with --force (Unix)
    #[cfg(unix)]
    {
        let link_path = dir.join("evil_link.bin");
        std::os::unix::fs::symlink(&dest, &link_path).unwrap();
        let sym_err = run_derive_command(
            &DeriveArgs {
                file: src.clone(),
                offset: "0".to_string(),
                length: None,
                steps: vec!["slice".into()],
                max_output: Some("16MiB".to_string()),
                out: Some(link_path),
                force: true,
                raw: false,
                format: Some(OutputFormat::Human),
            },
            &cfg,
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(sym_err.to_string().contains("symlink"));
    }

    // 3. Binary exit codes (0 ok, 2 all errors) + --agent-help TOON oracle
    let bin = Path::new(env!("CARGO_BIN_EXE_hexing-unit"));
    let ok_out = Command::new(bin)
        .args(["derive", src.to_str().unwrap(), "--step", "base64", "--step", "gzip", "--step", "xor:33", "--format", "toon"])
        .output()
        .unwrap();
    assert_eq!(ok_out.status.code(), Some(0));
    let _ = decode_toon_str(&String::from_utf8(ok_out.stdout).unwrap());

    // Transform error -> exit 2
    let bad_tx = Command::new(bin)
        .args(["derive", src.to_str().unwrap(), "--step", "gzip"])
        .output()
        .unwrap();
    assert_eq!(bad_tx.status.code(), Some(2));

    // Overwrite refused -> exit 2
    let bad_ow = Command::new(bin)
        .args(["derive", src.to_str().unwrap(), "--out", dest.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(bad_ow.status.code(), Some(2));

    // --agent-help contains derive_slot and decodes as valid TOON
    let help_out = Command::new(bin).arg("--agent-help").output().unwrap();
    assert_eq!(help_out.status.code(), Some(0));
    let help_str = String::from_utf8(help_out.stdout).unwrap();
    assert!(help_str.contains("derive_slot"));
    let _ = decode_toon_str(&help_str);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_tui_derive_modal_dsl_sanitization_error_preservation_and_gs_provenance() {
    // 1. Quote-aware DSL unit checks
    let q1 = parse_tui_derive_input(r#"+32 xor-utf8:"a|b@c" | rot:1 @my_lbl"#, 0x10).unwrap();
    assert_eq!(q1.offset, 0x10);
    assert_eq!(q1.length, Some(32));
    assert_eq!(q1.label.as_deref(), Some("my_lbl"));
    assert_eq!(
        q1.steps,
        vec![
            TransformStep::Xor {
                key: b"a|b@c".to_vec()
            },
            TransformStep::Rot {
                shift: 1,
                ascii_only: false
            },
        ]
    );

    // Unquoted @ inside xor-utf8 stays intact; whitespace-preceded @lbl at end is label
    let q2 = parse_tui_derive_input("xor-utf8:admin@corp @out", 0).unwrap();
    assert_eq!(q2.label.as_deref(), Some("out"));
    assert_eq!(
        q2.steps,
        vec![TransformStep::Xor {
            key: b"admin@corp".to_vec()
        }]
    );

    // Range-only defaults to Slice
    let q3 = parse_tui_derive_input("0x10..0x30 @hdr", 0).unwrap();
    assert_eq!(q3.offset, 0x10);
    assert_eq!(q3.length, Some(0x20));
    assert_eq!(q3.steps, vec![TransformStep::Slice]);
    assert_eq!(q3.label.as_deref(), Some("hdr"));

    let q4 = parse_tui_derive_input("+64", 0x100).unwrap();
    assert_eq!(q4.offset, 0x100);
    assert_eq!(q4.length, Some(64));
    assert_eq!(q4.steps, vec![TransformStep::Slice]);

    // Invalid forms rejected cleanly
    assert!(parse_tui_derive_input("", 0).is_err());
    assert!(parse_tui_derive_input("0x30..0x10", 0).is_err());
    assert!(parse_tui_derive_input("0x40 + 0x20 xor:5a", 0).is_err());
    assert!(parse_tui_derive_input("xor:5a | ", 0).is_err());

    // 2. End-to-end TUI App gt modal test
    let dir = unique_temp_dir("tui_derive");
    let file = dir.join("tui_src.bin");
    let mut payload = vec![0x00u8; 0x10];
    payload.extend_from_slice(&xor_bytes(b"TUI_CARVED_PAYLOAD_OK!", &[0x5a]));
    std::fs::write(&file, &payload).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&file).unwrap();
    let mut app = UIApp::with_plugin_manager(
        engine,
        TuiRuntimeConfig::default(),
        PluginManager::default(),
        Rect::new(0, 0, 120, 32),
    );

    // Open gt modal
    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    assert_eq!(app.input_mode, InputMode::Insert);
    assert!(matches!(app.active_modal, ActiveModal::Derive { .. }));

    // Control & Bidi characters MUST be silently filtered out
    app.dispatch_action(AppAction::TypeChar('\u{202E}')).unwrap();
    app.dispatch_action(AppAction::TypeChar('\x1b')).unwrap();
    app.dispatch_action(AppAction::TypeChar('\n')).unwrap();

    // Type an invalid pipeline and press Enter -> inline error preserved, modal stays open!
    for ch in "0x10+22 gzip".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();
    match &app.active_modal {
        ActiveModal::Derive { input, error } => {
            assert_eq!(input, "0x10+22 gzip");
            assert!(error.is_some(), "expected inline error for invalid gzip");
        }
        other => panic!("modal should remain open on error, got {other:?}"),
    }
    let modal_frame = render_app_text(&mut app, 120, 32);
    assert!(modal_frame.contains("Derive / Carve"));

    // Clear input with Backspace, type valid pipeline, confirm
    for _ in 0..20 {
        app.dispatch_action(AppAction::Backspace).unwrap();
    }
    for ch in "0x10+22 xor:5a @carved".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();

    // Modal closed, focus switched to derived://s2/carved
    assert!(matches!(app.active_modal, ActiveModal::None));
    assert_eq!(app.input_mode, InputMode::Normal);
    let focus_slot = app.engine.slots.focus_slot_ref().unwrap();
    assert!(focus_slot.is_derived());
    assert!(focus_slot.path.to_string_lossy().ends_with("/carved"));

    // Footer renders [DERIVED] badge
    let main_frame = render_app_text(&mut app, 120, 32);
    assert!(
        main_frame.contains("[DERIVED]"),
        "expected [DERIVED] badge in footer:\n{main_frame}"
    );

    // Open gs slot switcher -> displays sanitized producer & Source Range
    app.dispatch_action(AppAction::ToggleSlotSwitcher).unwrap();
    let gs_frame = render_app_text(&mut app, 160, 32);
    assert!(
        gs_frame.contains("xor(hex:5a)"),
        "expected producer in gs preview:\n{gs_frame}"
    );
    assert!(
        gs_frame.contains("0x10..0x26"),
        "expected Source Range in gs preview:\n{gs_frame}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_core_safety_b64_eviction_and_deleted_backing() {
    // 1. Chunked bounded Base64: multi-chunk (>16 KiB) succeeds, oversized rejected, mid-stream pad rejected
    let big_plain: Vec<u8> = (0..30_000usize).map(|i| (i % 251) as u8).collect();
    let big_b64 = STANDARD.encode(&big_plain);
    assert!(big_b64.len() > 32 * 1024);
    let decoded = execute_pipeline(
        big_b64.as_bytes().to_vec(),
        &[TransformStep::Base64 {
            url_safe: false,
            ignore_whitespace: true,
        }],
        32 * 1024,
        false,
    )
    .unwrap();
    assert_eq!(decoded, big_plain);

    // Tight max_output_bytes fails cleanly without decoding full payload
    let err_b64 = execute_pipeline(
        big_b64.as_bytes().to_vec(),
        &[TransformStep::Base64 {
            url_safe: false,
            ignore_whitespace: true,
        }],
        64,
        false,
    )
    .unwrap_err();
    assert!(err_b64.to_string().contains("max_output_bytes"));

    // Mid-stream padding across chunk boundary or inline rejected
    assert!(execute_pipeline(
        b"AAAA==AAAA".to_vec(),
        &[TransformStep::Base64 {
            url_safe: false,
            ignore_whitespace: false,
        }],
        1024,
        false,
    )
    .is_err());

    // 2. Quoted xor-utf8: rejects trailing garbage & unescaped inner quotes
    assert!(parse_tui_derive_input(r#"xor-utf8:"a|b"trailing"#, 0).is_err());
    assert!(parse_tui_derive_input(r#"xor-utf8:"a"foo"b""#, 0).is_err());
    // Unquoted xor-utf8 with " +..." or " .." must NOT trigger spaced-range false positive
    let ok_sp1 = parse_tui_derive_input("xor-utf8:foo +bar", 0).unwrap();
    assert_eq!(ok_sp1.steps, vec![TransformStep::Xor { key: b"foo +bar".to_vec() }]);
    let ok_sp2 = parse_tui_derive_input("xor-utf8:a ..b", 0).unwrap();
    assert_eq!(ok_sp2.steps, vec![TransformStep::Xor { key: b"a ..b".to_vec() }]);

    // 3. Direct execute_pipeline rejects out-of-range Rol/Ror bits
    assert!(execute_pipeline(vec![1, 2], &[TransformStep::Rol { bits: 0 }], 64, false).is_err());
    assert!(execute_pipeline(vec![1, 2], &[TransformStep::Ror { bits: 8 }], 64, false).is_err());

    // 4. Two-phase eviction: focus=true evicts newer ambient s2 BEFORE older Focus Slot s1!
    let dir = unique_temp_dir("evict_phase");
    let f1 = dir.join("f1.bin");
    let f2 = dir.join("f2.bin");
    std::fs::write(&f1, b"FOCUS_SLOT_SOURCE_BYTES").unwrap();
    std::fs::write(&f2, b"AMBIENT_SLOT_BYTES_HERE").unwrap();

    let mut eng = FileEngine::new(dir.clone(), 4096);
    eng.backing_config.mode = BackingMode::PagedPread;
    eng.slots = SlotManager::new(2, 1024 * 1024);
    eng.slots.set_auto_budget(false);
    eng.open_file(&f1).unwrap();
    let s1 = eng.slots.focus_id().unwrap();
    let s2 = eng
        .open_slot_with_options(&f2, None, None, None, false)
        .unwrap()
        .slot_id;
    let drv = eng
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(s1),
            offset: 0,
            length: Some(10),
            steps: vec![TransformStep::Slice],
            label: Some("keep_src".to_string()),
            focus: true,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert_eq!(drv.opened.evicted_slots, vec![s2], "ambient s2 must be evicted before focus s1");
    assert!(eng.slots.resolve_target(Some(s1)).is_ok(), "source Focus Slot s1 must survive");

    // 5. Preflight fails fast when protected_ram > max_memory_bytes
    let mut over_eng = FileEngine::new(dir.clone(), 4096);
    over_eng.backing_config.mode = BackingMode::Snapshot;
    over_eng.slots = SlotManager::new(4, 1024 * 1024);
    over_eng.slots.set_auto_budget(false);
    over_eng.open_file(&f1).unwrap();
    over_eng.slots.set_memory_budget(4); // lower below s1 snapshot size (23 B)
    let err_over = over_eng
        .slots
        .preflight_derived_slot_budget("lbl", "slice", false)
        .unwrap_err();
    assert!(err_over.to_string().contains("Memory budget exceeded"));

    // 6. Unlinked PagedPread file flags stale_source = true on derive_slot (B3)
    let f_unlink = dir.join("unlinked_pread.bin");
    std::fs::write(&f_unlink, b"UNLINKED_PREAD_CONTENT").unwrap();
    let mut eng_u = FileEngine::new(dir.clone(), 4096);
    eng_u.backing_config.mode = BackingMode::PagedPread;
    eng_u.open_file(&f_unlink).unwrap();
    let su = eng_u.slots.focus_id().unwrap();
    std::fs::remove_file(&f_unlink).unwrap();
    let du = eng_u
        .derive_slot(&DeriveSlotRequest {
            slot_id: Some(su),
            offset: 0,
            length: Some(8),
            steps: vec![TransformStep::Slice],
            label: Some("unlinked".to_string()),
            focus: false,
            max_output_bytes: 1024,
        })
        .unwrap();
    assert!(du.stale_source, "unlinked PagedPread file must report stale_source=true");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_regressions_mcp_cols_rows_wire_codes_all_slots_and_list_changed() {
    use std::io::{BufReader, Cursor};

    let dir = unique_temp_dir("mcp_audit");
    let so_dir = ensure_file_inspector_so_dir();
    let file = dir.join("carrier.bin");
    let mut payload = b"FIND_ME_DISK_488b05c3".to_vec();
    payload.extend_from_slice(&xor_bytes(b"FIND_ME_DERIVED_488b05c3", &[0x5a]));
    std::fs::write(&file, &payload).unwrap();

    let mut pm = PluginManager::default();
    pm.scan_plugin_dir(&so_dir);
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&file).unwrap();
    let mut server = McpServer::new(engine, pm);

    // 1. Verify cols/rows bounds and extra negative cases return InvalidArgs (-32602)
    for bad in [
        serde_json::json!({ "op": "slice", "include_viewport": true, "cols": 5000, "rows": 1 }),
        serde_json::json!({ "op": "slice", "include_viewport": true, "cols": 1, "rows": 5000 }),
        serde_json::json!({ "op": "slice", "include_viewport": true, "cols": 1024, "rows": 1024 }),
        serde_json::json!({ "op": "slice", "cols": 999999 }),
        serde_json::json!({ "op": "slice", "url_safe": true }),
        serde_json::json!({ "op": "slice", "bits": 2 }),
        serde_json::json!({ "steps": vec![serde_json::json!({"op":"slice"}); MAX_TRANSFORM_STEPS + 1] }),
    ] {
        let err = server.handle_tool_call("derive_slot", bad.clone()).unwrap_err();
        assert!(matches!(err, McpError::InvalidArgs(_)), "expected InvalidArgs for {bad}, got {err:?}");
    }

    // 2. Wire-level JSON-RPC test: -32602 vs isError:true + notifications/tools/list_changed off plugin view
    let wire_reqs = [
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "derive_slot", "arguments": { "op": "slice", "cols": 5000 } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "derive_slot", "arguments": { "op": "gzip" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "set_view_mode", "arguments": { "view_id": "plugin.file_inspector" } }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "derive_slot",
                "arguments": {
                    "offset": 21,
                    "op": "xor",
                    "key_hex": "5a",
                    "label": "decoded_part",
                    "focus": true
                }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {
                "name": "search",
                "arguments": { "query": "FIND_ME_", "mode": "text", "scope": "all_slots" }
            }
        }),
    ];
    let mut input_wire = String::new();
    for r in &wire_reqs {
        input_wire.push_str(&r.to_string());
        input_wire.push('\n');
    }
    let mut out_wire = Vec::new();
    server
        .run_stdio(BufReader::new(Cursor::new(input_wire.into_bytes())), &mut out_wire)
        .unwrap();
    let msgs: Vec<serde_json::Value> = String::from_utf8(out_wire)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();

    // id 2 -> JSON-RPC -32602 (InvalidParams)
    let r2 = msgs.iter().find(|m| m.get("id") == Some(&serde_json::json!(2))).unwrap();
    assert_eq!(r2["error"]["code"], -32602);
    // id 3 -> MCP tool execution error (isError: true, no JSON-RPC error object)
    let r3 = msgs.iter().find(|m| m.get("id") == Some(&serde_json::json!(3))).unwrap();
    assert_eq!(r3["result"]["isError"], true);
    // Both set_view_mode (to plugin) AND derive_slot(focus=true, back to core.hex_symbol) emit notifications/tools/list_changed
    let list_changed_count = msgs
        .iter()
        .filter(|m| m.get("method") == Some(&serde_json::json!("notifications/tools/list_changed")))
        .count();
    assert_eq!(list_changed_count, 2, "expected 2 list_changed notifications, msgs={msgs:?}");

    // id 6 -> all_slots search finds matches in BOTH disk s1 and derived s2!
    let r6 = msgs.iter().find(|m| m.get("id") == Some(&serde_json::json!(6))).unwrap();
    let all_val = mcp_toon_value(&r6["result"]);
    assert_eq!(all_val["matches"].as_array().unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&so_dir);
}

#[test]
fn test_audit_regressions_tui_background_search_tiny_term_and_discoverability() {
    use hexing_unit::app_config::McpConfig;
    use hexing_unit::capabilities::{core_capabilities, render_cli_human_footer, render_mcp_instructions};
    use hexing_unit::config::{KeyBindings, Theme};
    use hexing_unit::ui::FooterState;
    use hexing_unit::ui_transform::{render_derive_modal, tail_fit_display_width};

    // 1. tail_fit_display_width edge cases: max_cols == 0, combining marks, CJK wide chars
    assert_eq!(tail_fit_display_width("hello", 0), "");
    assert_eq!(tail_fit_display_width("e\u{0301}bc", 2), "bc");
    assert_eq!(tail_fit_display_width("ab中文", 4), "中文");
    assert_eq!(tail_fit_display_width("ab中文", 3), "文");

    // 2. Tiny-terminal rendering safety (40x10, 8x6, 40x4, 0x0)
    let theme = Theme::default();
    let bindings = KeyBindings::default();
    for (w, h) in [(40u16, 10u16), (8, 6), (40, 4), (0, 0)] {
        let backend = TestBackend::new(w.max(1), h.max(1));
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                render_derive_modal(
                    f,
                    Rect::new(0, 0, w, h),
                    &theme,
                    &bindings,
                    "s1\u{202E}bad",
                    0x40,
                    "+64 xor:5a",
                    Some("A very long actionable error message that wraps cleanly across narrow widths"),
                );
            })
            .unwrap();
    }

    // 3. Keybinding, parse_action, capabilities, and help discoverability
    assert_eq!(
        KeyBindings::parse_action("OpenDeriveModal").unwrap(),
        AppAction::OpenDeriveModal
    );
    assert!(core_capabilities().iter().any(|c| c.id == "derive"));
    assert!(render_cli_human_footer().contains("derive"));
    assert!(render_mcp_instructions(Path::new("."), &McpConfig::default(), &[]).contains("derive_slot"));

    // 4. Welcome screen gt -> ErrorBanner (no open slot)
    let dir = unique_temp_dir("tui_audit");
    let empty_eng = FileEngine::new(dir.clone(), 4096);
    let mut welcome_app = UIApp::with_plugin_manager(
        empty_eng,
        TuiRuntimeConfig::default(),
        PluginManager::default(),
        Rect::new(0, 0, 100, 30),
    );
    welcome_app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    assert!(matches!(welcome_app.active_modal, ActiveModal::None));

    // 5. BackgroundSearch cleared on gt confirm + external file growth + modal isolation + 512B cap + chaining
    let file = dir.join("grow.bin");
    std::fs::write(&file, vec![0x41u8; 64]).unwrap();
    let mut eng = FileEngine::new(dir.clone(), 4096);
    eng.backing_config.mode = BackingMode::PagedPread;
    eng.open_file(&file).unwrap();
    let mut app = UIApp::with_plugin_manager(
        eng,
        TuiRuntimeConfig::default(),
        PluginManager::default(),
        Rect::new(0, 0, 120, 32),
    );

    // Simulate active BackgroundSearch footer state
    app.footer_state = FooterState::BackgroundSearch;
    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    assert!(app.active_modal.is_text_input());

    // Normal actions blocked while Derive modal open
    let cursor_before = app.get_cursor_offset();
    app.dispatch_action(AppAction::Quit).unwrap();
    app.dispatch_action(AppAction::MoveCursorRight).unwrap();
    app.dispatch_action(AppAction::CloseSlot).unwrap();
    assert!(matches!(app.active_modal, ActiveModal::Derive { .. }));
    assert_eq!(app.get_cursor_offset(), cursor_before);

    // Esc dismisses cleanly to Normal without changing focus
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert!(matches!(app.active_modal, ActiveModal::None));
    assert_eq!(app.input_mode, InputMode::Normal);

    // Grow file externally on disk from 64 -> 320 bytes, then derive 0x100+16 via gt!
    let mut grown = vec![0x41u8; 256];
    grown.extend_from_slice(b"GROWN_TAIL_16B!!");
    grown.extend_from_slice(&[0x42u8; 48]);
    std::fs::write(&file, &grown).unwrap();

    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    // Test 512-byte UTF-8 boundary cap (510 ASCII + 4-byte emoji rejected without overflow)
    for _ in 0..510 {
        app.dispatch_action(AppAction::TypeChar('a')).unwrap();
    }
    app.dispatch_action(AppAction::TypeChar('🦀')).unwrap(); // 4 bytes -> 514 > 512, must not push
    if let ActiveModal::Derive { input, .. } = &app.active_modal {
        assert_eq!(input.len(), 510);
    } else {
        panic!("expected Derive modal");
    }
    // Dismiss & reopen clean
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();

    for ch in "0x100+16 slice @grown".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();
    assert!(matches!(app.active_modal, ActiveModal::None));
    assert_eq!(app.footer_state, FooterState::Normal, "BackgroundSearch must not remain stuck");
    let focused_1 = app.engine.slots.focus_slot_ref().unwrap();
    assert!(focused_1.is_derived());
    assert_eq!(focused_1.file_size(), 16);

    // Chain derived -> derived via gt
    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    for ch in "+5 rot-ascii:13 @chain2".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();
    let focused_2 = app.engine.slots.focus_slot_ref().unwrap();
    assert!(focused_2.is_derived());
    assert_eq!(focused_2.file_size(), 5);
    assert!(focused_2.path.to_string_lossy().ends_with("/chain2"));

    let _ = std::fs::remove_dir_all(&dir);
}
