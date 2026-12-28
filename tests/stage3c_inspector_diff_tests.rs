//! Stage 3C Integration, Security, Layout & Regression Tests:
//! - Live Data Inspector core SSOT (`src/inspector.rs`): LE/BE scalars, IEEE-754 floats,
//!   strict EOF truncation, UTF-8/Bidi/control sanitization, viewport-edge reads across
//!   all 3 backings + `derived://`, `Mmap` external truncation (`SIGBUS`-safe), stale-pin
//!   immunity, and `O(log N)` peer-diff resolution (cross-slot, same-slot, tails).
//! - Inline Diff Highlighting (`src/transformer.rs`, `src/engine.rs`, `src/engine_cross_slot.rs`,
//!   `src/theme.rs`): Vim `guibg` guard, slot A/B/same-slot/unrelated-slot/tail projection,
//!   strict precedence (`Cursor > ActiveSearchMatch > SearchMatch > ActiveDiffByte > DiffByte`),
//!   UTF-8 continuation bytes, reciprocal TOON parity, `]d`/`[d`, `Esc`/`Ctrl-c` 3-tier
//!   dismissal, stale/close invalidation, and view-switch restoration.
//! - TUI Bottom Dock & Breakpoints (`src/ui_inspector.rs`, `src/ui.rs`): `i` toggle,
//!   cursor visibility on viewport shrink, layer guards (`Welcome`/`FuzzyFinder`), and
//!   adaptive rendering across `120x30`, `80x24`, `70x20`, `70x13`, `80x9`, `40x16`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use hexing_unit::backing::{BackingConfig, BackingKind, ByteRange};
use hexing_unit::config::{AppAction, Theme, TuiRuntimeConfig, ViewMode};
use hexing_unit::diff_stream::DiffBudget;
use hexing_unit::engine::{EngineStatus, FileEngine};
use hexing_unit::inspector::{
    inspect_focus_slot, write_f32, write_f64, write_utf8_safe, DataInspectorSnapshot,
    Utf8Inspection,
};
use hexing_unit::slots::SlotOrigin;
use hexing_unit::transformer::{DiffHighlightRange, HexSymbolTransformer, SpanToken, ViewTransformer};
use hexing_unit::ui::{AppLayer, UIApp, ViewportLayout};
use hexing_unit::ui_inspector::{
    inspector_dock_height, INSPECTOR_COMPACT_HEIGHT, INSPECTOR_FULL_HEIGHT,
};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

fn make_temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hexing_unit_stage3c_{}_{}",
        name,
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn render_to_string(app: &mut UIApp, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.render_view(frame);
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
fn test_inspector_all_scalar_types_endianness_and_floats() {
    let raw = [0x80u8, 0x01, 0x02, 0x40, 0x00, 0x00, 0xF0, 0x3F];
    let snap = DataInspectorSnapshot::from_bytes(0x10, 64, &raw);
    assert_eq!(snap.u8_val(), Some(0x80));
    assert_eq!(snap.i8_val(), Some(-128));
    assert_eq!(snap.u16_le(), Some(0x0180));
    assert_eq!(snap.u16_be(), Some(0x8001));
    assert_eq!(snap.i16_le(), Some(0x0180i16));
    assert_eq!(snap.i16_be(), Some(0x8001u16 as i16));
    assert_eq!(snap.u32_le(), Some(0x4002_0180));
    assert_eq!(snap.u32_be(), Some(0x8001_0240));
    assert_eq!(snap.i32_le(), Some(0x4002_0180i32));
    assert_eq!(snap.i32_be(), Some(0x8001_0240u32 as i32));
    assert_eq!(snap.u64_le(), Some(0x3FF0_0000_4002_0180));
    assert_eq!(snap.u64_be(), Some(0x8001_0240_0000_F03F));
    assert_eq!(snap.i64_le(), Some(0x3FF0_0000_4002_0180i64));
    assert_eq!(snap.i64_be(), Some(0x8001_0240_0000_F03Fu64 as i64));

    // IEEE-754 special values and scientific mantissa-only trimming (never corrupting 1e10 -> 1e1!)
    let mut s = String::new();
    for (val, expected) in [
        (0.0f64, "0.0"),
        (-0.0f64, "-0.0"),
        (f64::INFINITY, "+inf"),
        (f64::NEG_INFINITY, "-inf"),
        (f64::NAN, "NaN"),
        (-f64::NAN, "-NaN"),
        (1.5f64, "1.5"),
        (42.0f64, "42.0"),
        (1.0e10f64, "1e10"),
        (-2.5e-6f64, "-2.5e-6"),
        (f64::MIN_POSITIVE / 2.0, "1.11254e-308"),
    ] {
        s.clear();
        write_f64(&mut s, val, true).unwrap();
        assert_eq!(s, expected, "write_f64({val:?})");
    }

    s.clear();
    write_f32(&mut s, 1.0e10f32, false).unwrap();
    assert_eq!(s, "1e10");

    // Verify LE/BE f32 & f64 exact bit patterns
    let f64_bytes = (-42.25f64).to_le_bytes();
    let snap_f = DataInspectorSnapshot::from_bytes(0, 8, &f64_bytes);
    assert_eq!(snap_f.f64_le(), Some(-42.25f64));
    let f32_bytes = 3.5f32.to_be_bytes();
    let snap_f32 = DataInspectorSnapshot::from_bytes(0, 4, &f32_bytes);
    assert_eq!(snap_f32.f32_be(), Some(3.5f32));
    assert_eq!(snap_f32.f64_be(), None);
}

#[test]
fn test_inspector_strict_eof_truncation_never_fabricates_bytes() {
    let empty = DataInspectorSnapshot::empty(0, 0);
    assert_eq!(empty.u8_val(), None);
    assert_eq!(empty.i8_val(), None);
    assert_eq!(empty.u16_le(), None);
    assert_eq!(empty.u32_le(), None);
    assert_eq!(empty.u64_le(), None);
    assert_eq!(empty.f32_le(), None);
    assert_eq!(empty.f64_le(), None);
    assert_eq!(empty.utf8(), Utf8Inspection::Empty);

    let one = DataInspectorSnapshot::from_bytes(9, 10, &[0x41]);
    assert_eq!(one.u8_val(), Some(0x41));
    assert_eq!(one.i8_val(), Some(65));
    assert_eq!(one.u16_le(), None);
    assert_eq!(one.u16_be(), None);
    assert_eq!(one.u32_le(), None);
    assert_eq!(one.u64_le(), None);

    let three = DataInspectorSnapshot::from_bytes(7, 10, &[0x01, 0x02, 0x03]);
    assert!(three.u16_le().is_some());
    assert!(three.i16_be().is_some());
    assert_eq!(three.u32_le(), None);
    assert_eq!(three.f32_le(), None);

    let seven = DataInspectorSnapshot::from_bytes(3, 10, &[1, 2, 3, 4, 5, 6, 7]);
    assert!(seven.u32_le().is_some());
    assert!(seven.f32_be().is_some());
    assert_eq!(seven.u64_le(), None);
    assert_eq!(seven.i64_le(), None);
    assert_eq!(seven.f64_le(), None);

    let eight = DataInspectorSnapshot::from_bytes(0, 8, &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(eight.u64_le().is_some());
    assert!(eight.u64_be().is_some());
    assert!(eight.f64_le().is_some());
    assert!(eight.f64_be().is_some());
}

#[test]
fn test_inspector_utf8_and_terminal_security_sanitization() {
    let cases: &[(&[u8], &str)] = &[
        (b"A", "'A' (U+0041, 1B)"),
        ("é".as_bytes(), "'é' (U+00E9, 2B)"),
        ("€".as_bytes(), "'€' (U+20AC, 3B)"),
        ("🚀".as_bytes(), "'🚀' (U+1F680, 4B)"),
        (b"\x00", "NUL (U+0000, 1B)"),
        (b"\x1b[31m", "ESC (U+001B, 1B)"),
        (b"\x7f", "DEL (U+007F, 1B)"),
        ("\u{009B}".as_bytes(), "CTRL (U+009B, 2B)"),
        ("\u{202E}".as_bytes(), "BIDI (U+202E, 3B)"),
        ("\u{2066}".as_bytes(), "BIDI (U+2066, 3B)"),
        ("\u{00AD}".as_bytes(), "FMT (U+00AD, 2B)"),
        ("\u{2028}".as_bytes(), "FMT (U+2028, 3B)"),
        ("\u{FEFF}".as_bytes(), "FMT (U+FEFF, 3B)"),
        ("\u{E0001}".as_bytes(), "FMT (U+E0001, 4B)"),
        ("\u{00A0}".as_bytes(), "WS (U+00A0, 2B)"),
        (b"\xF0\x9F", "trunc 0xF0"),
        (b"\x80\x41", "inv 0x80"),
        (b"\xFF", "inv 0xFF"),
    ];

    for &(raw, expected) in cases {
        let snap = DataInspectorSnapshot::from_bytes(0, raw.len() as u64, raw);
        let mut rendered = String::new();
        write_utf8_safe(&mut rendered, snap.utf8(), true).unwrap();
        assert_eq!(rendered, expected, "bytes={raw:02x?}");
        // Security invariant: rendered output must NEVER contain raw controls or Bidi/tag chars.
        assert!(
            !rendered.chars().any(|c| c.is_control()
                || hexing_plugin_sdk::text::is_bidi_or_zero_width(c)),
            "unsanitized control/bidi leaked in {rendered:?}"
        );
    }

    // Valid leading char followed by invalid byte still decodes the leading char cleanly
    let mixed = DataInspectorSnapshot::from_bytes(0, 2, &[b'Z', 0xFF]);
    assert_eq!(
        mixed.utf8(),
        Utf8Inspection::Valid {
            ch: 'Z',
            byte_len: 1
        }
    );
}

#[test]
fn test_inspector_viewport_edge_across_all_backings_and_derived() {
    let dir = make_temp_dir("backings");
    let path = dir.join("pattern.bin");
    let payload: Vec<u8> = (0u16..256).map(|i| (i & 0xFF) as u8).collect();
    fs::write(&path, &payload).unwrap();

    // Test across HeapSnapshot, Mmap, and PagedPread!
    let configs = [
        (
            BackingKind::HeapSnapshot,
            BackingConfig {
                heap_snapshot_threshold: 1024 * 1024,
                max_memory_bytes: Some(16 * 1024 * 1024),
                ..BackingConfig::default()
            },
        ),
        (
            BackingKind::Mmap,
            BackingConfig {
                heap_snapshot_threshold: 0,
                max_memory_bytes: Some(16 * 1024 * 1024),
                ..BackingConfig::default()
            },
        ),
        (
            BackingKind::PagedPread,
            BackingConfig {
                heap_snapshot_threshold: 0,
                max_memory_bytes: Some(16 * 1024 * 1024),
                no_mmap: true,
                ..BackingConfig::default()
            },
        ),
    ];

    for (expected_kind, bcfg) in configs {
        let mut engine = FileEngine::new(dir.clone(), 4096);
        engine.set_backing_config(bcfg);
        engine.open_file(&path).unwrap();
        assert_eq!(
            engine.slots.focus_slot_ref().unwrap().backing_kind(),
            expected_kind
        );

        // Viewport covers [0, 32), cursor sits at offset 30 (only 2 bytes in viewport, 226 left in file!)
        engine.transform_active_view(16, 2);
        engine.cursor_offset = 30;

        let snap = inspect_focus_slot(&engine).unwrap();
        assert_eq!(snap.len, 8, "backing={expected_kind:?}");
        assert!(!snap.read_error);
        assert_eq!(snap.valid_bytes(), &payload[30..38]);
        assert_eq!(
            snap.u64_le(),
            Some(u64::from_le_bytes(payload[30..38].try_into().unwrap()))
        );
    }

    // Also verify derived:// slot inspection
    let mut engine = FileEngine::new(dir.clone(), 4096);
    let derived_bytes = vec![0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE];
    engine
        .open_derived_slot(
            "carved",
            Arc::new(derived_bytes.clone()),
            SlotOrigin {
                source_slot: None,
                source_range: Some(ByteRange {
                    start: 0,
                    end: Some(8),
                }),
                producer: "test".to_string(),
            },
            true,
        )
        .unwrap();
    engine.cursor_offset = 0;
    let snap = inspect_focus_slot(&engine).unwrap();
    assert_eq!(snap.u32_be(), Some(0xDEAD_BEEF));
    assert_eq!(snap.u64_be(), Some(0xDEAD_BEEF_CAFE_BABE));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_inspector_mmap_external_truncation_sigbus_safe_and_stale_pin_immunity() {
    let dir = make_temp_dir("mmap_trunc");
    let path = dir.join("trunc.bin");
    fs::write(&path, vec![0xAAu8; 4096]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.set_backing_config(BackingConfig {
        heap_snapshot_threshold: 0,
        max_memory_bytes: Some(16 * 1024 * 1024),
        ..BackingConfig::default()
    });
    engine.open_file(&path).unwrap();
    assert_eq!(
        engine.slots.focus_slot_ref().unwrap().backing_kind(),
        BackingKind::Mmap
    );
    engine.slots.pin_region(None, 0, 64, Some("hdr".into())).unwrap();
    engine.transform_active_view(16, 4);

    // Externally truncate and overwrite on disk while Mmap + pin are active!
    {
        let mut f = fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
        f.write_all(&[0x11, 0x22, 0x33]).unwrap();
        f.sync_all().unwrap();
    }

    // Must NOT SIGBUS and must NOT return stale 0xAA pin bytes!
    engine.cursor_offset = 0;
    let snap = inspect_focus_slot(&engine).unwrap();
    assert!(!snap.read_error);
    assert_eq!(snap.len, 3);
    assert_eq!(snap.valid_bytes(), &[0x11, 0x22, 0x33]);
    assert_eq!(snap.u32_le(), None);

    // Reading past the new truncated EOF must cleanly yield len = 0 without SIGBUS!
    engine.cursor_offset = 1024;
    let snap_past = inspect_focus_slot(&engine).unwrap();
    assert_eq!(snap_past.len, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_theme_default_embedded_diff_styles_and_vim_guibg_guard() {
    let embedded = Theme::default_embedded();
    assert!(
        embedded.diff_byte.bg.is_some(),
        "default embedded theme must have visible diff_byte background"
    );
    assert!(
        embedded.active_diff_byte.bg.is_some(),
        "default embedded theme must have visible active_diff_byte background"
    );
    assert_ne!(
        embedded.active_diff_byte, embedded.style_other,
        "active_diff_byte must never collapse into Normal/style_other"
    );

    // Custom Vim theme WITH explicit guibg IS adopted
    let custom_vim = r#"
        hi Normal guifg=#ffffff guibg=#000000
        hi DiffChange guifg=#eeeeee guibg=#112233
        hi DiffText guifg=#ffffff guibg=#445566
    "#;
    let custom = Theme::from_str_with_source(custom_vim, "<test>").unwrap();
    assert_eq!(
        custom.diff_byte.bg,
        Some(ratatui::style::Color::Rgb(0x11, 0x22, 0x33))
    );
    assert_eq!(
        custom.active_diff_byte.bg,
        Some(ratatui::style::Color::Rgb(0x44, 0x55, 0x66))
    );

    // Custom Vim theme with guibg=NONE falls back to high-contrast crimson defaults
    let fg_only_vim = r#"
        hi Normal guifg=#ffffff guibg=#000000
        hi DiffChange guifg=#ff0000 guibg=NONE
        hi DiffText guifg=#ffffff guibg=NONE
    "#;
    let fallback = Theme::from_str_with_source(fg_only_vim, "<test-fg-only>").unwrap();
    assert_eq!(fallback.diff_byte, Theme::default().diff_byte);
    assert_eq!(fallback.active_diff_byte, Theme::default().active_diff_byte);
}

#[test]
fn test_inline_diff_highlights_projection_precedence_continuation_and_parity() {
    let dir = make_temp_dir("diff_hl");
    let path_a = dir.join("a.bin");
    let path_b = dir.join("b.bin");
    let path_c = dir.join("c.bin");

    // Include multi-byte UTF-8 '€' (E2 82 AC) at offset 8..11 in file A, modified in file B
    // Plus file A has 4 extra tail bytes at [24..28)
    let mut bytes_a = b"01234567\xe2\x82\xacXXXXX________TAIL".to_vec();
    let mut bytes_b = b"01234567\xe2\x82\xacXXXXX________".to_vec();
    bytes_b[2] = b'Z'; // DiffRun 0: offset 2, len 1 (active)
    bytes_b[9] = 0x83; // DiffRun 1: offset 9 (UTF-8 continuation byte of '€'!), len 2
    bytes_b[10] = 0xAD;
    bytes_a[16] = b'A';
    bytes_b[16] = b'B'; // DiffRun 2: offset 16, len 1

    fs::write(&path_a, &bytes_a).unwrap();
    fs::write(&path_b, &bytes_b).unwrap();
    fs::write(&path_c, vec![b'C'; 32]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    let sa = engine.slots.focus_id().unwrap();
    engine.open_file(&path_b).unwrap();
    let sb = engine.slots.focus_id().unwrap();
    engine.open_file(&path_c).unwrap();
    let sc = engine.slots.focus_id().unwrap();
    engine.focus_slot(sb).unwrap();
    engine.focus_slot(sa).unwrap();

    // Baseline TOON agent representation BEFORE compare_slots (reciprocal parity check!)
    engine.cursor_offset = 0;
    engine.transform_active_view(16, 4);
    let baseline_toon = engine.active_agent_representation().to_string();

    let cancel = Arc::new(AtomicBool::new(false));
    let res = engine
        .compare_slots(sa, 0, None, sb, 0, None, DiffBudget::default(), &cancel, None)
        .unwrap();
    assert_eq!(res.diffs.len(), 3);
    assert_eq!(res.tail_a_bytes, 4);
    assert!(res.done);

    // Search match overlapping DiffRun 2 (offset 16) + Cursor at offset 2 (DiffRun 0):
    // Precedence check: Cursor(2) > ActiveSearchMatch(16) > ActiveDiffByte > DiffByte!
    engine.cursor_offset = 2;
    engine.grep_state.matches = vec![hexing_unit::search::GrepMatch { file_path: PathBuf::new(), start: 16, end: 17, preview: String::new() }];
    engine.grep_state.active_match_index = Some(0);
    engine.is_dirty = true;
    engine.transform_active_view(16, 4);

    // Reciprocal parity: agent_buffer must be IDENTICAL (except grep header if matches set, so check with matches cleared too)
    let hex_t = {
        let mut t = HexSymbolTransformer::new();
        t.transform(&bytes_a, 16, 0, 0, &[], None).unwrap();
        let plain_toon = t.get_agent_representation().to_string();
        t.set_diff_highlights(&[
            DiffHighlightRange { start: 2, end: 3, active: true },
            DiffHighlightRange { start: 9, end: 11, active: false },
            DiffHighlightRange { start: 24, end: 28, active: false },
        ]);
        t.transform(&bytes_a, 16, 0, 0, &[], None).unwrap();
        assert_eq!(plain_toon, t.get_agent_representation(), "diff highlights must not mutate TOON agent_buffer");
        assert_eq!(baseline_toon, plain_toon);
        t
    };

    // Inspect exact SpanTokens on Hex & Symbol panes!
    assert_eq!(hex_t.hex_span_descriptors[0].token, SpanToken::Cursor);
    assert_eq!(hex_t.hex_span_descriptors[2].token, SpanToken::ActiveDiffByte);
    assert_eq!(hex_t.str_span_descriptors[2].token, SpanToken::ActiveDiffByte);
    // Offset 9 & 10 are UTF-8 continuation bytes of '€' (at 8..11) -> BOTH get DiffByte in Hex & Symbol!
    assert_eq!(hex_t.hex_span_descriptors[9].token, SpanToken::DiffByte);
    assert_eq!(hex_t.str_span_descriptors[9].token, SpanToken::DiffByte);
    assert_eq!(hex_t.hex_span_descriptors[10].token, SpanToken::DiffByte);
    assert_eq!(hex_t.str_span_descriptors[10].token, SpanToken::DiffByte);
    // Tail bytes 24..28 get DiffByte
    assert_eq!(hex_t.hex_span_descriptors[24].token, SpanToken::DiffByte);
    assert_eq!(hex_t.str_span_descriptors[27].token, SpanToken::DiffByte);

    // Precedence check: Cursor > ActiveSearchMatch > SearchMatch > ActiveDiffByte > DiffByte
    let mut prec_t = HexSymbolTransformer::new();
    prec_t.set_diff_highlights(&[
        DiffHighlightRange { start: 0, end: 5, active: true },
        DiffHighlightRange { start: 5, end: 7, active: false },
    ]);
    let matches = [
        hexing_unit::search::GrepMatch { file_path: PathBuf::new(), start: 1, end: 2, preview: String::new() },
        hexing_unit::search::GrepMatch { file_path: PathBuf::new(), start: 2, end: 3, preview: String::new() },
    ];
    prec_t.transform(&bytes_a[..8], 8, 0, 0, &matches, Some(0)).unwrap();
    assert_eq!(prec_t.hex_span_descriptors[0].token, SpanToken::Cursor);
    assert_eq!(prec_t.hex_span_descriptors[1].token, SpanToken::ActiveSearchMatch);
    assert_eq!(prec_t.hex_span_descriptors[2].token, SpanToken::SearchMatch);
    assert_eq!(prec_t.hex_span_descriptors[3].token, SpanToken::ActiveDiffByte);
    assert_eq!(prec_t.hex_span_descriptors[5].token, SpanToken::DiffByte);
    assert_eq!(prec_t.hex_span_descriptors[7].token, SpanToken::Byte(hexing_unit::buffered_file::ByteCategory::Digit));

    // Verify peer_diff resolution on Focus Slot A (in DiffRun 0, DiffRun 1, and Tail)
    engine.cursor_offset = 2;
    let snap_a = inspect_focus_slot(&engine).unwrap();
    let pd0 = snap_a.peer_diff.expect("peer diff at offset 2");
    assert_eq!(pd0.peer_slot, sb);
    assert_eq!(pd0.peer_offset, Some(2));
    assert_eq!(pd0.peer_byte, Some(b'Z'));
    assert!(!pd0.is_tail);

    engine.cursor_offset = 25;
    let snap_tail = inspect_focus_slot(&engine).unwrap();
    let pd_tail = snap_tail.peer_diff.expect("peer diff in tail");
    assert!(pd_tail.is_tail);
    assert_eq!(pd_tail.peer_byte, None);

    // Focus unrelated slot s3 -> ZERO diff highlights & peer_diff = None!
    engine.focus_slot(sc).unwrap();
    engine.cursor_offset = 2;
    engine.transform_active_view(16, 4);
    assert!(inspect_focus_slot(&engine).unwrap().peer_diff.is_none());

    // Same-slot diff (sa offset 0..8 vs sa offset 16..24): BOTH sides highlighted & peer_diff works on BOTH!
    engine.focus_slot(sa).unwrap();
    engine
        .compare_slots(sa, 0, Some(8), sa, 16, Some(8), DiffBudget::default(), &cancel, None)
        .unwrap();
    engine.cursor_offset = 0;
    let snap_same_a = inspect_focus_slot(&engine).unwrap();
    assert_eq!(snap_same_a.peer_diff.unwrap().peer_offset, Some(16));
    engine.cursor_offset = 16;
    let snap_same_b = inspect_focus_slot(&engine).unwrap();
    assert_eq!(snap_same_b.peer_diff.unwrap().peer_offset, Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_esc_dismiss_hierarchy_view_switch_and_tail_only_jump() {
    let dir = make_temp_dir("esc_hier");
    let path_a = dir.join("short.bin");
    let path_b = dir.join("long.bin");
    fs::write(&path_a, b"HELLO_WORLD_0123").unwrap();
    fs::write(&path_b, b"HELLO_WORLD_0123_EXTRA_TAIL").unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    engine.open_file(&path_b).unwrap();

    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    let _ = render_to_string(&mut app, 80, 24);

    // Compare tail-only difference via CompareSlots ('gd') -> jumps to tail offset 16!
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert!(app.engine.compare_state.is_some());
    assert_eq!(app.engine.cursor_offset, 16);

    // Populate search AND an error banner while compare_state is active
    app.engine.grep_state.query = "HELLO".to_string();
    app.engine.grep_state.matches = vec![hexing_unit::search::GrepMatch { file_path: PathBuf::new(), start: 0, end: 5, preview: String::new() }];
    app.engine
        .set_status(EngineStatus::ErrorBanner("transient".into()));

    // 1st Esc (DismissFinder): clears search ONLY, keeps compare_state!
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert!(app.engine.grep_state.matches.is_empty());
    assert!(app.engine.compare_state.is_some());

    // Switching PlainText -> Hex preserves compare_state & restores diff highlights!
    app.engine.set_view_mode(ViewMode::PlainText);
    app.engine.set_view_mode(ViewMode::Hex);
    assert!(app.engine.compare_state.is_some());

    // 2nd Esc (DismissFinder): clears compare_state!
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert!(app.engine.compare_state.is_none());
    assert!(matches!(app.engine.status(), EngineStatus::ErrorBanner(_)));

    // 3rd Esc (DismissFinder): clears stuck ErrorBanner back to Ready!
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert_eq!(*app.engine.status(), EngineStatus::Ready);

    // Also verify Ctrl-c (CancelSearch) clears compare_state identically
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert!(app.engine.compare_state.is_some());
    app.dispatch_action(AppAction::CancelSearch).unwrap();
    assert!(app.engine.compare_state.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_tui_inspector_dock_toggle_cursor_visibility_and_breakpoints() {
    let dir = make_temp_dir("tui_dock");
    let path_a = dir.join("elf.bin");
    let path_b = dir.join("elf_mod.bin");
    let mut payload = vec![0x00u8; 512];
    payload[0..8].copy_from_slice(&[0x7F, b'E', b'L', b'F', 0x02, 0x01, 0x01, 0x00]);
    payload[304..312].copy_from_slice(&[0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48]);
    let mut payload_b = payload.clone();
    payload_b[0] = 0x7E;
    fs::write(&path_a, &payload).unwrap();
    fs::write(&path_b, &payload_b).unwrap();

    // 1. Guard on Welcome layer: 'i' must NOT flip inspector_visible
    let welcome_app_engine = FileEngine::new(dir.clone(), 4096);
    let mut welcome_app = UIApp::new(
        welcome_app_engine,
        TuiRuntimeConfig::default(),
        Rect::new(0, 0, 80, 24),
    );
    assert!(matches!(welcome_app.layers[0], AppLayer::Welcome(_)));
    welcome_app
        .dispatch_action(AppAction::ToggleDataInspector)
        .unwrap();
    assert!(!welcome_app.inspector_visible);

    // 2. Open file at 80x24, place cursor on bottom row (row 19, offset 304), then press 'i'!
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    let _ = render_to_string(&mut app, 80, 24);
    let cols = app.bytes_per_line().unwrap();
    let initial_rows = app.visible_rows().unwrap();
    assert_eq!(initial_rows, 20);
    app.engine.cursor_offset = (19 * cols) as u64;
    app.engine.is_dirty = true;
    let _ = render_to_string(&mut app, 80, 24);

    // Toggle inspector ON ('i'): layout shrinks to 12 rows; cursor MUST stay visible (local_row < 12)!
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(app.inspector_visible);
    let screen_80x24 = render_to_string(&mut app, 80, 24);
    let layout_cols = app.bytes_per_line().unwrap();
    let layout_rows = app.visible_rows().unwrap();
    assert_eq!(app.inspector_area().unwrap().height, INSPECTOR_FULL_HEIGHT);
    assert_eq!(layout_rows, 12);
    let view_start = app.engine.active_view().unwrap().viewport_start_offset();
    let view_end = view_start + (layout_cols * layout_rows) as u64;
    assert!(
        app.engine.cursor_offset >= view_start && app.engine.cursor_offset < view_end,
        "cursor {} must remain visible in [{}, {}) after toggling inspector",
        app.engine.cursor_offset,
        view_start,
        view_end
    );
    assert!(screen_80x24.contains("u16 L:"), "missing u16 in 80x24 dock");
    assert!(screen_80x24.contains("u32 L:"), "missing u32 in 80x24 dock");
    assert!(screen_80x24.contains("u64 L:"), "missing u64 in 80x24 dock");
    assert!(screen_80x24.contains("i64 L:"), "missing i64 in 80x24 dock");
    assert!(screen_80x24.contains("f32 L:"), "missing f32 in 80x24 dock");
    assert!(screen_80x24.contains("f64 L:"), "missing f64 in 80x24 dock");

    // 3. Compare slots + move to offset 0 -> peer diff tag appears in dock title!
    app.engine.open_file(&path_b).unwrap();
    app.engine.focus_slot(hexing_unit::slots::SlotId(1)).unwrap();
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    let screen_diff = render_to_string(&mut app, 120, 30);
    assert!(
        screen_diff.contains("Data Inspector @ 0x00000000 (0)")
            && screen_diff.contains("s1:7f!=s2:7e"),
        "expected peer diff tag in wide dock:\n{screen_diff}"
    );

    // 4. Adaptive height & width breakpoints (no panics!)
    assert_eq!(inspector_dock_height(24, true), INSPECTOR_FULL_HEIGHT);
    assert_eq!(inspector_dock_height(13, true), INSPECTOR_COMPACT_HEIGHT);
    assert_eq!(inspector_dock_height(9, true), 0);
    assert_eq!(inspector_dock_height(24, false), 0);

    let screen_compact = render_to_string(&mut app, 70, 13);
    assert_eq!(
        app.inspector_area().unwrap().height,
        INSPECTOR_COMPACT_HEIGHT
    );
    assert!(screen_compact.contains("u16:"));

    let screen_tiny = render_to_string(&mut app, 80, 9);
    assert!(app.inspector_area().is_none());
    assert!(screen_tiny.contains("[Insp:h>=11]"));

    let _screen_narrow = render_to_string(&mut app, 40, 16);
    assert!(app.inspector_area().is_some());

    // 5. Works alongside PlainText view too
    app.engine.set_view_mode(ViewMode::PlainText);
    app.sync_active_slot_layer();
    let screen_txt = render_to_string(&mut app, 80, 24);
    assert!(screen_txt.contains("Insp @ 0x00000000"));

    // Verify ViewportLayout::compute default has inspector_area == None
    let default_layout = ViewportLayout::compute(Rect::new(0, 0, 80, 24), app.engine.transformer.as_ref());
    assert!(default_layout.inspector_area.is_none());

    let _ = fs::remove_dir_all(&dir);
}


fn render_and_buffer(app: &mut UIApp, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            app.render_view(frame);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn count_cells_with_bg(buf: &ratatui::buffer::Buffer, bg: Option<ratatui::style::Color>) -> usize {
    let area = buf.area;
    let mut count = 0;
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            if buf[(x, y)].bg == bg.unwrap_or(ratatui::style::Color::Reset) {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn test_audit_e2e_diff_cell_styles_stepping_view_switch_and_invalidation() {
    let dir = make_temp_dir("audit_e2e_diff");
    let path_a = dir.join("a.bin");
    let path_b = dir.join("b.bin");
    let path_c = dir.join("c.bin");

    let mut bytes_a = vec![b'A'; 128];
    let mut bytes_b = vec![b'A'; 128];
    bytes_b[4] = b'X';  // DiffRun 0 at offset 4
    bytes_b[20] = b'Y'; // DiffRun 1 at offset 20
    bytes_b[36] = b'Z'; // DiffRun 2 at offset 36
    fs::write(&path_a, &bytes_a).unwrap();
    fs::write(&path_b, &bytes_b).unwrap();
    fs::write(&path_c, vec![b'C'; 128]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    let sa = engine.slots.focus_id().unwrap();
    engine.open_file(&path_b).unwrap();
    let sb = engine.slots.focus_id().unwrap();
    engine.open_file(&path_c).unwrap();
    let sc = engine.slots.focus_id().unwrap();
    engine.focus_slot(sb).unwrap();
    engine.focus_slot(sa).unwrap();

    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    let theme = app.config.theme;
    let _ = render_and_buffer(&mut app, 80, 24);

    // 1. Trigger CompareSlots ('gd'): jumps cursor to offset 4 (DiffRun 0 active),
    //    move cursor off offset 4 so ActiveDiffByte is directly visible in TestBackend cells!
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert_eq!(app.engine.cursor_offset, 4);
    app.engine.cursor_offset = 0;
    app.engine.is_dirty = true;
    let buf0 = render_and_buffer(&mut app, 80, 24);
    assert!(
        count_cells_with_bg(&buf0, theme.active_diff_byte.bg) >= 2,
        "expected active_diff_byte bg cells in rendered Hex+Symbol panes"
    );
    assert!(
        count_cells_with_bg(&buf0, theme.diff_byte.bg) >= 4,
        "expected diff_byte bg cells for inactive runs in rendered Hex+Symbol panes"
    );

    // 2. Step NextDiff (']d') across runs 0 -> 1 -> 2 -> wrap 0, and PrevDiff ('[d') back to 2
    app.dispatch_action(AppAction::NextDiff).unwrap();
    assert_eq!(app.engine.cursor_offset, 20);
    assert_eq!(app.engine.compare_state.as_ref().unwrap().active_diff_index, Some(1));
    app.dispatch_action(AppAction::NextDiff).unwrap();
    assert_eq!(app.engine.cursor_offset, 36);
    app.dispatch_action(AppAction::NextDiff).unwrap();
    assert_eq!(app.engine.cursor_offset, 4);
    app.dispatch_action(AppAction::PrevDiff).unwrap();
    assert_eq!(app.engine.cursor_offset, 36);

    // 3. Switch PlainText -> Hex: diff highlights MUST restore on the new HexSymbolTransformer!
    app.engine.set_view_mode(ViewMode::PlainText);
    app.sync_active_slot_layer();
    let _ = render_and_buffer(&mut app, 80, 24);
    app.engine.set_view_mode(ViewMode::Hex);
    app.sync_active_slot_layer();
    app.engine.cursor_offset = 0;
    app.engine.is_dirty = true;
    let buf_restored = render_and_buffer(&mut app, 80, 24);
    assert!(
        count_cells_with_bg(&buf_restored, theme.active_diff_byte.bg) >= 2,
        "PlainText -> Hex switch must restore active_diff_byte highlights"
    );

    // 4. Cross-view step_diff_jump: focus s3 in PlainText, press ]d -> focuses s1 (Hex) aligned to hex cols!
    app.engine.focus_slot(sc).unwrap();
    app.engine.set_view_mode(ViewMode::PlainText);
    app.sync_active_slot_layer();
    let _ = render_and_buffer(&mut app, 80, 24);
    app.dispatch_action(AppAction::NextDiff).unwrap();
    assert_eq!(app.engine.slots.focus_id(), Some(sa));
    let _ = render_and_buffer(&mut app, 80, 24);
    let hex_cols = app.bytes_per_line().unwrap();
    let hex_start = app.engine.active_view().unwrap().viewport_start_offset();
    assert_eq!(
        hex_start % hex_cols as u64,
        0,
        "cross-view ]d jump must align Hex viewport to hex cols ({hex_cols}), got start {hex_start}"
    );

    // 5. Partial budgeted diff (done == false): no false tail highlight & footer shows Diff [1/1+]
    let cancel = Arc::new(AtomicBool::new(false));
    let partial_budget = DiffBudget {
        max_diffs: 1,
        ..DiffBudget::default()
    };
    let partial = app
        .engine
        .compare_slots(sa, 0, None, sb, 0, None, partial_budget, &cancel, None)
        .unwrap();
    assert!(!partial.done);
    let screen_partial = render_to_string(&mut app, 100, 24);
    assert!(
        screen_partial.contains("Diff [1/1+]"),
        "expected partial diff badge Diff [1/1+]:\n{screen_partial}"
    );

    // 6. Close compared slot sb -> clears compare_state AND removes diff bg cells on next render!
    app.engine.close_slot(sb).unwrap();
    assert!(app.engine.compare_state.is_none());
    let buf_closed = render_and_buffer(&mut app, 80, 24);
    assert_eq!(count_cells_with_bg(&buf_closed, theme.active_diff_byte.bg), 0);
    assert_eq!(count_cells_with_bg(&buf_closed, theme.diff_byte.bg), 0);

    // 7. Re-open sb, compare, externally mutate sa -> stale invalidation clears diff cells!
    bytes_a[0] = b'Q';
    app.engine.open_file(&path_b).unwrap();
    app.engine.focus_slot(sa).unwrap();
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert!(app.engine.compare_state.is_some());
    fs::write(&path_a, &bytes_a).unwrap();
    if let Some(slot) = app.engine.slots.focus_slot_mut() {
        let _ = slot.check_freshness();
    }
    let buf_stale = render_and_buffer(&mut app, 80, 24);
    assert!(app.engine.compare_state.is_none());
    assert_eq!(count_cells_with_bg(&buf_stale, theme.active_diff_byte.bg), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_theme_contrast_guards_vim_links_and_key_normalization() {
    use hexing_unit::config::KeyBindings;
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::style::Color;

    // 1. Gruvbox/Nord DiffDelete fg == bg trap must be rejected (fall back to crimson defaults)
    let hidden_delete = r#"
        hi Normal guifg=#ebdbb2 guibg=#282828
        hi DiffDelete guifg=#282828 guibg=#282828
        hi DiffText guifg=#ebdbb2 guibg=#282828
    "#;
    let t_hidden = Theme::from_str_with_source(hidden_delete, "<gruvbox-trap>").unwrap();
    assert_eq!(t_hidden.diff_byte, Theme::default().diff_byte);
    assert_eq!(t_hidden.active_diff_byte, Theme::default().active_diff_byte);

    // 2. guibg with guifg=NONE picks dark fg on light bg and white fg on dark bg
    let no_fg_vim = r#"
        hi Normal guifg=#ffffff guibg=#000000
        hi DiffChange guifg=NONE guibg=#112233
        hi DiffText guifg=NONE guibg=#ffff00
    "#;
    let t_nofg = Theme::from_str_with_source(no_fg_vim, "<nofg>").unwrap();
    assert_eq!(t_nofg.diff_byte.fg, Some(Color::Rgb(255, 255, 255)));
    assert_eq!(t_nofg.active_diff_byte.fg, Some(Color::Rgb(18, 18, 24)));

    // 3. hi default, highlight!, hi! link, inline comments, and duplicate merges
    let advanced_vim = r#"
        hi Normal guifg=#ffffff guibg=#101010 " base normal
        hi default DiffChange guibg=#223344 " inline comment
        hi DiffChange guifg=#eeddcc
        highlight! CustomActive guifg=#ffffff guibg=#552233
        hi! link DiffText CustomActive " linked active diff
    "#;
    let t_adv = Theme::from_str_with_source(advanced_vim, "<advanced>").unwrap();
    assert_eq!(t_adv.diff_byte.bg, Some(Color::Rgb(0x22, 0x33, 0x44)));
    assert_eq!(t_adv.diff_byte.fg, Some(Color::Rgb(0xee, 0xdd, 0xcc)));
    assert_eq!(t_adv.active_diff_byte.bg, Some(Color::Rgb(0x55, 0x22, 0x33)));

    // 4. <S-i> parsed sequence normalized identically to Crossterm normalize_key_event
    let parsed = KeyBindings::parse_sequence("<S-i>").unwrap();
    assert_eq!(parsed, vec![(KeyCode::Char('I'), KeyModifiers::SHIFT)]);
}

#[test]
fn test_audit_tui_routing_chords_plaintext_resync_and_footer_budget() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use hexing_unit::config::InputMode;

    let dir = make_temp_dir("audit_tui_routing");
    let path_a = dir.join("lines.txt");
    let path_b = dir.join("lines_b.txt");
    // 24 short 8-byte lines = 192 bytes
    let mut txt_a = String::new();
    for i in 0..24 {
        txt_a.push_str(&format!("line_{i:02}\n"));
    }
    let mut txt_b = txt_a.clone();
    txt_b.replace_range(0..1, "L");
    fs::write(&path_a, &txt_a).unwrap();
    fs::write(&path_b, &txt_b).unwrap();

    // 1. Single-slot 'gd' shows error banner
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    let _ = render_to_string(&mut app, 80, 24);
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert!(matches!(app.engine.status(), EngineStatus::ErrorBanner(_)));

    // 2. Open equal copy -> 'gd' clears prior ErrorBanner and renders Diff [equal]
    let path_eq = dir.join("eq.txt");
    fs::write(&path_eq, &txt_a).unwrap();
    app.engine.open_file(&path_eq).unwrap();
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert_eq!(*app.engine.status(), EngineStatus::Ready);
    let eq_screen = render_to_string(&mut app, 80, 24);
    assert!(eq_screen.contains("Diff [equal]"), "missing Diff [equal]:\n{eq_screen}");
    assert!(eq_screen.contains("%)"), "80-col footer clipped percentage:\n{eq_screen}");
    assert!(eq_screen.contains("[HEAP]"), "80-col footer clipped backing badge:\n{eq_screen}");

    // 3. 'i' is blocked while Help / Goto / Derive / FuzzyFinder modals are open
    app.dispatch_action(AppAction::ShowHelpModal).unwrap();
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(!app.inspector_visible);
    app.dispatch_action(AppAction::DismissFinder).unwrap();

    app.dispatch_action(AppAction::OpenGotoPrompt).unwrap();
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(!app.inspector_visible);
    app.dispatch_action(AppAction::DismissFinder).unwrap();

    app.dispatch_action(AppAction::OpenDeriveModal).unwrap();
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(!app.inspector_visible);
    app.dispatch_action(AppAction::DismissFinder).unwrap();

    app.dispatch_action(AppAction::ToggleFuzzyFinder).unwrap();
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(!app.inspector_visible);
    app.dispatch_action(AppAction::DismissFinder).unwrap();

    // 4. Pending chord 'g' + Esc AND 'g' + Ctrl-c cancel chord WITHOUT wiping compare_state!
    assert!(app.engine.compare_state.is_some());
    app.sequence_accumulator.push((KeyCode::Char('g'), KeyModifiers::NONE));
    app.sequence_accumulator.push((KeyCode::Esc, KeyModifiers::NONE));
    app.resolve_and_dispatch_key(KeyCode::Esc, KeyModifiers::NONE, InputMode::Normal).unwrap();
    assert!(app.engine.compare_state.is_some(), "g + Esc must NOT clear compare_state");

    app.sequence_accumulator.push((KeyCode::Char('g'), KeyModifiers::NONE));
    app.sequence_accumulator.push((KeyCode::Char('c'), KeyModifiers::CONTROL));
    app.resolve_and_dispatch_key(KeyCode::Char('c'), KeyModifiers::CONTROL, InputMode::Normal).unwrap();
    assert!(app.engine.compare_state.is_some(), "g + Ctrl-c must NOT clear compare_state");

    // 5. Search error + 1st Esc clears BOTH grep_state.error AND ErrorBanner while keeping compare_state!
    app.engine.grep_state.error = Some("bad regex".to_string());
    app.engine.set_status(EngineStatus::ErrorBanner("bad regex".to_string()));
    app.dispatch_action(AppAction::DismissFinder).unwrap();
    assert!(app.engine.grep_state.error.is_none());
    assert_eq!(*app.engine.status(), EngineStatus::Ready);
    assert!(app.engine.compare_state.is_some());

    // 6. PlainText cursor on line 18 (offset 18*8 = 144) stays visible after toggling 'i' ON!
    app.engine.set_view_mode(ViewMode::PlainText);
    app.sync_active_slot_layer();
    app.engine.cursor_offset = 18 * 8;
    app.engine.is_dirty = true;
    let _ = render_to_string(&mut app, 80, 24);
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    assert!(app.inspector_area().is_some(), "cached_layout must update immediately on toggle");
    let _ = render_to_string(&mut app, 80, 24);
    let pt_start = app.engine.active_view().unwrap().viewport_start_offset();
    assert!(
        pt_start > 0 && pt_start <= app.engine.cursor_offset,
        "PlainText viewport must advance to keep cursor visible on line 18 (got start={pt_start})"
    );

    // 7. 80x9 footer with compare_state + [Insp:h>=11] + ErrorBanner preserves [ERROR: ...] and [SNAP]
    app.engine.set_status(EngineStatus::ErrorBanner("disk".to_string()));
    let tiny_screen = render_to_string(&mut app, 80, 9);
    assert!(tiny_screen.contains("[ERROR: disk]"), "footer clipped error banner:\n{tiny_screen}");
    assert!(tiny_screen.contains("[HEAP]"), "footer clipped backing badge:\n{tiny_screen}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_audit_inspector_edge_cases_wide_emoji_empty_file_and_peer_delta_gt_32() {
    let dir = make_temp_dir("audit_insp_edges");
    let empty_path = dir.join("empty.bin");
    let emoji_path = dir.join("emoji.bin");
    let long_a = dir.join("long_a.bin");
    let long_b = dir.join("long_b.bin");

    fs::write(&empty_path, b"").unwrap();
    let mut emoji_bytes = Vec::from("🚀".as_bytes());
    emoji_bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04]);
    fs::write(&emoji_path, &emoji_bytes).unwrap();
    fs::write(&long_a, vec![b'A'; 128]).unwrap();
    fs::write(&long_b, vec![b'B'; 128]).unwrap();

    // 1. Empty 0-byte file: no redundant [EOF 0/8B] in title, clean empty-file message
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&empty_path).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    app.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    let empty_screen = render_to_string(&mut app, 80, 24);
    assert!(!empty_screen.contains("[EOF 0/8B]"), "0-byte file should not show [EOF 0/8B]");
    assert!(empty_screen.contains("empty file"));

    // 2. Wide emoji '🚀' at width=78 (standard=false -> narrow? no: 78-2=76 < 78, so fits cleanly) and 80 (inner=78)
    app.engine.open_file(&emoji_path).unwrap();
    app.engine.cursor_offset = 0;
    let screen_78 = render_to_string(&mut app, 78, 24);
    assert!(screen_78.contains("U+1F680"), "U+1F680 clipped at width=78:\n{screen_78}");
    let screen_80 = render_to_string(&mut app, 80, 24);
    assert!(screen_80.contains("U+1F680"), "U+1F680 clipped at width=80:\n{screen_80}");

    // 3. 70x20 narrow full dock + 0x0 + large->tiny->large resize cycle (zero panics!)
    let screen_70 = render_to_string(&mut app, 70, 20);
    assert!(screen_70.contains("u16 L:") && screen_70.contains("f64 L:"));
    let _ = render_to_string(&mut app, 0, 0);
    let _ = render_to_string(&mut app, 80, 9);
    let _ = render_to_string(&mut app, 120, 30);

    // 4. peer_diff with delta >= 32 (outside 32B preview!) + same-slot @0x... peer offset tag
    let mut eng2 = FileEngine::new(dir.clone(), 4096);
    eng2.open_file(&long_a).unwrap();
    let sa = eng2.slots.focus_id().unwrap();
    eng2.open_file(&long_b).unwrap();
    let sb = eng2.slots.focus_id().unwrap();
    eng2.focus_slot(sa).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    eng2.compare_slots(sa, 0, None, sb, 0, None, DiffBudget::default(), &cancel, None)
        .unwrap();
    eng2.cursor_offset = 40; // delta 40 >= 32 preview length!
    let snap40 = inspect_focus_slot(&eng2).unwrap();
    let pd40 = snap40.peer_diff.expect("peer diff at delta 40");
    assert_eq!(pd40.peer_byte, Some(b'B'));

    // Out-of-range active_diff_index in jump_diff must never panic!
    eng2.compare_state.as_mut().unwrap().active_diff_index = Some(999);
    let _ = eng2.jump_diff(false, 16, 12).unwrap();
    eng2.compare_state.as_mut().unwrap().active_diff_index = Some(usize::MAX);
    let _ = eng2.jump_diff(true, 16, 12).unwrap();

    // Same-slot diff dock title shows @0x... peer offset
    let mut same_bytes = vec![b'A'; 64];
    same_bytes[32..64].fill(b'Z');
    let same_path = dir.join("same.bin");
    fs::write(&same_path, &same_bytes).unwrap();
    let mut eng3 = FileEngine::new(dir.clone(), 4096);
    eng3.open_file(&same_path).unwrap();
    let s1 = eng3.slots.focus_id().unwrap();
    eng3.compare_slots(s1, 0, Some(32), s1, 32, Some(32), DiffBudget::default(), &cancel, None)
        .unwrap();
    eng3.cursor_offset = 0;
    let mut app3 = UIApp::new(eng3, TuiRuntimeConfig::default(), Rect::new(0, 0, 120, 30));
    app3.dispatch_action(AppAction::ToggleDataInspector).unwrap();
    let same_screen = render_to_string(&mut app3, 120, 30);
    assert!(
        same_screen.contains("s1:41!=s1:5a@0x20"),
        "expected same-slot peer offset @0x20:\n{same_screen}"
    );

    // 5. External truncation to 0 bytes resets viewport_start_offset to 0
    let trunc0_path = dir.join("trunc0.bin");
    fs::write(&trunc0_path, vec![0x55u8; 4096]).unwrap();
    let mut eng4 = FileEngine::new(dir.clone(), 4096);
    eng4.set_backing_config(BackingConfig {
        heap_snapshot_threshold: 0,
        max_memory_bytes: Some(16 * 1024 * 1024),
        ..BackingConfig::default()
    });
    eng4.open_file(&trunc0_path).unwrap();
    eng4.cursor_offset = 1024;
    eng4.transform_active_view(16, 16);
    assert!(eng4.active_view().unwrap().viewport_start_offset() > 0);
    fs::write(&trunc0_path, b"").unwrap();
    eng4.transform_active_view(16, 16);
    assert_eq!(eng4.active_view().unwrap().viewport_start_offset(), 0);
    assert_eq!(eng4.cursor_offset, 0);

    let _ = fs::remove_dir_all(&dir);
}
