//! Unit tests migrated from `src/config.rs` and `src/slots.rs` to preserve AST governance headroom.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyModifiers};
use hexing_unit::backing::{BackingConfig, BackingKind, BackingMode};
use hexing_unit::config::{
    AppAction, GrepSearchState, InputMode, KeyBindings, PaneKind, PaneMetadata, PaneWidth,
    SequenceResult, ViewKeyBindings, PANE_ID_ADDRESS, PANE_ID_CONTENT, PANE_ID_HEX,
    PANE_ID_LINE_NUM, PANE_ID_SYMBOL, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use hexing_unit::slots::{PinId, SlotId, SlotManager};

fn sample_wc(cols: usize) -> usize {
    cols * 3
}

#[test]
fn test_pane_kind_variants_and_classification() {
    assert!(PaneKind::Header.is_header());
    assert!(!PaneKind::Header.is_content());
    assert!(PaneKind::Content.is_content());
    assert!(!PaneKind::Content.is_header());
}

#[test]
fn test_pane_kind_copy_eq_hash() {
    let a = PaneKind::Header;
    let b = a;
    assert_eq!(a, b);
    assert_eq!(PaneKind::Header, PaneKind::Header);
    assert_ne!(PaneKind::Header, PaneKind::Content);

    let mut set = HashSet::new();
    set.insert(PaneKind::Header);
    set.insert(PaneKind::Content);
    assert_eq!(set.len(), 2);
}

#[test]
fn test_pane_width_variants_and_semantics() {
    let expected = hexing_unit::ui::layout_consts::ADDRESS_WIDTH_CHAR as usize;
    let fixed = PaneWidth::Fixed(expected);
    match fixed {
        PaneWidth::Fixed(w) => assert_eq!(w, expected),
        _ => panic!("expected Fixed"),
    }

    let two = PaneWidth::Proportional(2);
    let one = PaneWidth::Proportional(1);
    assert_eq!(two, PaneWidth::Proportional(2));
    assert_ne!(two, one);

    let copy = two;
    assert_eq!(two, copy);

    assert!(!format!("{fixed:?}").is_empty());
    assert!(!format!("{two:?}").is_empty());
}

#[test]
fn test_pane_metadata_construction_and_access() {
    let pm = PaneMetadata {
        id: Cow::Borrowed("hex"),
        header: Cow::Borrowed("Hex Bytes"),
        suggested_width: PaneWidth::Proportional(2),
        kind: PaneKind::Content,
        worst_case_chars_per_row: sample_wc,
    };
    assert_eq!(pm.id, "hex");
    assert_eq!(pm.header, "Hex Bytes");
    assert_eq!(pm.suggested_width, PaneWidth::Proportional(2));
    assert_eq!(pm.kind, PaneKind::Content);
    assert_eq!((pm.worst_case_chars_per_row)(16), 48);
}

#[test]
fn test_pane_metadata_purity_and_clone() {
    let pm = PaneMetadata {
        id: Cow::Owned("dynamic_pane".to_string()),
        header: Cow::Owned("Dynamic Pane".to_string()),
        suggested_width: PaneWidth::Fixed(10),
        kind: PaneKind::Header,
        worst_case_chars_per_row: sample_wc,
    };
    assert_eq!(
        (pm.worst_case_chars_per_row)(16),
        (pm.worst_case_chars_per_row)(16)
    );
    let cloned = pm.clone();
    assert_eq!(
        (
            cloned.id.as_ref(),
            cloned.header.as_ref(),
            (cloned.worst_case_chars_per_row)(8),
            (pm.worst_case_chars_per_row)(8)
        ),
        ("dynamic_pane", "Dynamic Pane", 24, 24)
    );
}

#[test]
fn test_grep_search_state_default() {
    let s = GrepSearchState::default();
    assert!(
        s.query.is_empty()
            && s.matches.is_empty()
            && s.active_match_index.is_none()
            && !s.is_searching
            && s.error.is_none()
            && !s.has_more_forward
            && !s.has_more_backward
            && s.cancel_token.is_none()
    );
}

#[test]
fn test_parse_key_combo_special_keys() {
    assert_eq!(
        KeyBindings::parse_key_combo("<Enter>"),
        Some((KeyCode::Enter, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<Esc>"),
        Some((KeyCode::Esc, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<Up>"),
        Some((KeyCode::Up, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<Down>"),
        Some((KeyCode::Down, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<BS>"),
        Some((KeyCode::Backspace, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<Backspace>"),
        Some((KeyCode::Backspace, KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<Tab>"),
        Some((KeyCode::Tab, KeyModifiers::NONE))
    );
}

#[test]
fn test_parse_key_combo_modifiers() {
    assert_eq!(
        KeyBindings::parse_key_combo("<C-p>"),
        Some((KeyCode::Char('p'), KeyModifiers::CONTROL))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<S-k>"),
        Some((KeyCode::Char('k'), KeyModifiers::SHIFT))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<A-x>"),
        Some((KeyCode::Char('x'), KeyModifiers::ALT))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<C-Enter>"),
        Some((KeyCode::Enter, KeyModifiers::CONTROL))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<C-BS>"),
        Some((KeyCode::Backspace, KeyModifiers::CONTROL))
    );
}

#[test]
fn test_parse_key_combo_plain_keys() {
    assert_eq!(
        KeyBindings::parse_key_combo("q"),
        Some((KeyCode::Char('q'), KeyModifiers::NONE))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("G"),
        Some((KeyCode::Char('G'), KeyModifiers::SHIFT))
    );
}

#[test]
fn test_multi_modifier_loop_parsing() {
    assert_eq!(
        KeyBindings::parse_key_combo("<C-S-A-Esc>"),
        Some((
            KeyCode::Esc,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT
        ))
    );
    assert_eq!(
        KeyBindings::parse_key_combo("<C-A-x>"),
        Some((
            KeyCode::Char('x'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        ))
    );
}

#[test]
fn test_multi_key_sequence_parsing_and_resolution() {
    let bindings = KeyBindings::default();
    let gg_seq = KeyBindings::parse_sequence("gg").unwrap();
    assert_eq!(gg_seq.len(), 2);
    assert_eq!(gg_seq[0], (KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(gg_seq[1], (KeyCode::Char('g'), KeyModifiers::NONE));

    let res = bindings.resolve_sequence(InputMode::Normal, &gg_seq);
    assert_eq!(res, SequenceResult::Complete(AppAction::ScrollToTop));

    let g_only = vec![(KeyCode::Char('g'), KeyModifiers::NONE)];
    let res_g = bindings.resolve_sequence(InputMode::Normal, &g_only);
    assert_eq!(res_g, SequenceResult::Pending);
}

#[test]
fn test_insert_mode_fallback_priority() {
    let bindings = KeyBindings::default();

    let seq_a = vec![(KeyCode::Char('a'), KeyModifiers::NONE)];
    let res_a = bindings.resolve_sequence(InputMode::Insert, &seq_a);
    assert_eq!(res_a, SequenceResult::Complete(AppAction::TypeChar('a')));

    let seq_shift_a = vec![(KeyCode::Char('A'), KeyModifiers::SHIFT)];
    let res_shift_a = bindings.resolve_sequence(InputMode::Insert, &seq_shift_a);
    assert_eq!(
        res_shift_a,
        SequenceResult::Complete(AppAction::TypeChar('A'))
    );

    let seq_bs = vec![(KeyCode::Backspace, KeyModifiers::NONE)];
    let res_bs = bindings.resolve_sequence(InputMode::Insert, &seq_bs);
    assert_eq!(res_bs, SequenceResult::Complete(AppAction::Backspace));

    let seq_esc = vec![(KeyCode::Esc, KeyModifiers::NONE)];
    let res_esc = bindings.resolve_sequence(InputMode::Insert, &seq_esc);
    assert_eq!(res_esc, SequenceResult::Complete(AppAction::DismissFinder));
}

#[test]
fn test_transformer_and_pane_constants() {
    assert_eq!(TRANSFORMER_ID_HEX_SYMBOL, "core.hex_symbol");
    assert_eq!(TRANSFORMER_ID_PLAIN_TEXT, "core.plain_text");
    assert_eq!(PANE_ID_ADDRESS, "address");
    assert_eq!(PANE_ID_HEX, "hex");
    assert_eq!(PANE_ID_SYMBOL, "symbol");
    assert_eq!(PANE_ID_LINE_NUM, "line_num");
    assert_eq!(PANE_ID_CONTENT, "content");
}

#[test]
fn test_view_key_bindings_creation_and_resolution() {
    let mut vkb = ViewKeyBindings::new("test.view");
    assert_eq!(vkb.view_id, "test.view");
    assert!(vkb.resolve(KeyCode::Char('j'), KeyModifiers::NONE).is_none());

    vkb.register(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        AppAction::MoveCursorDown,
    );
    assert_eq!(
        vkb.resolve(KeyCode::Char('j'), KeyModifiers::NONE),
        Some(AppAction::MoveCursorDown)
    );
}

fn make_temp_file(dir: &std::path::Path, name: &str, data: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(data).unwrap();
    std::fs::canonicalize(&path).unwrap()
}

#[test]
fn test_slot_and_pin_id_parsing() {
    assert_eq!(SlotId::parse("s1"), Some(SlotId(1)));
    assert_eq!(SlotId::parse("S42"), Some(SlotId(42)));
    assert_eq!(SlotId::parse("7"), Some(SlotId(7)));
    assert_eq!(SlotId::parse("s0"), None);
    assert_eq!(SlotId::parse("abc"), None);
    assert_eq!(SlotId(3).to_string(), "s3");

    assert_eq!(PinId::parse("p1"), Some(PinId(1)));
    assert_eq!(PinId::parse("P9"), Some(PinId(9)));
    assert_eq!(PinId::parse("2"), Some(PinId(2)));
    assert_eq!(PinId::parse("p0"), None);
    assert_eq!(PinId(5).to_string(), "p5");
}

#[test]
fn test_open_reuse_preserves_cursor_and_honors_explicit_backing() {
    let dir = std::env::temp_dir().join("hexing_slots_reuse_test_ext");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file_a = make_temp_file(&dir, "a.bin", &vec![b'A'; 4096]);

    let mut mgr = SlotManager::new(8, 1024 * 1024);
    let pread_cfg = BackingConfig {
        mode: BackingMode::PagedPread,
        ..Default::default()
    };
    let r1 = mgr
        .open_slot(file_a.clone(), Some(512), &pread_cfg, true)
        .unwrap();
    assert!(!r1.reused);
    assert_eq!(r1.slot_id, SlotId(1));
    assert_eq!(r1.cursor_offset, 512);
    assert_eq!(r1.backing, BackingKind::PagedPread);

    let auto_cfg = BackingConfig::default();
    let r2 = mgr
        .open_slot(file_a.clone(), None, &auto_cfg, true)
        .unwrap();
    assert!(r2.reused);
    assert_eq!(r2.slot_id, SlotId(1));
    assert_eq!(r2.cursor_offset, 512);
    assert_eq!(r2.backing, BackingKind::PagedPread);

    let snap_cfg = BackingConfig {
        mode: BackingMode::Snapshot,
        ..Default::default()
    };
    let r3 = mgr.open_slot(file_a, None, &snap_cfg, true).unwrap();
    assert!(r3.reused);
    assert_eq!(r3.slot_id, SlotId(1));
    assert_eq!(r3.cursor_offset, 512);
    assert_eq!(r3.backing, BackingKind::HeapSnapshot);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_ambient_lru_eviction_protects_focus_slot() {
    let dir = std::env::temp_dir().join("hexing_slots_evict_test_ext");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = make_temp_file(&dir, "f1.bin", &vec![1u8; 400]);
    let f2 = make_temp_file(&dir, "f2.bin", &vec![2u8; 400]);
    let f3 = make_temp_file(&dir, "f3.bin", &vec![3u8; 400]);

    let mut mgr = SlotManager::new(8, 900);
    let snap_cfg = BackingConfig {
        mode: BackingMode::Snapshot,
        ..Default::default()
    };

    let r1 = mgr.open_slot(f1, None, &snap_cfg, true).unwrap();
    let r2 = mgr.open_slot(f2, None, &snap_cfg, false).unwrap();
    assert_eq!(mgr.focus_id(), Some(r1.slot_id));
    assert_eq!(mgr.total_ram_bytes(), 800);

    let r3 = mgr.open_slot(f3, None, &snap_cfg, false).unwrap();
    assert_eq!(r3.evicted_slots, vec![r2.slot_id]);
    assert_eq!(mgr.focus_id(), Some(r1.slot_id));
    assert!(mgr.resolve_target(Some(r1.slot_id)).is_ok());
    assert!(mgr.resolve_target(Some(r2.slot_id)).is_err());
    assert!(mgr.resolve_target(Some(r3.slot_id)).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

mod migrated_engine_tests {
    use std::io::Write;
    use std::path::PathBuf;

    use hexing_unit::buffered_file::{HexSymbolTransformer, PlainTextTransformer};
    use hexing_unit::config::{
        ViewMode, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
    };
    use hexing_unit::engine::{EngineSignal, FileEngine};

    fn create_test_file(name: &str, content: &[u8]) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(content).unwrap();
        std::fs::canonicalize(&path).unwrap()
    }

    #[test]
    fn test_file_engine_creation_and_open() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_file.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert!(engine.active_view().is_none());

        engine.open_file(&path).unwrap();
        assert!(engine.active_view().is_some());
        assert_eq!(engine.active_path(), Some(path.as_path()));
        assert_eq!(engine.cursor_offset, 0);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_idempotent_set_view_mode() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);

        assert_eq!(engine.view_mode, ViewMode::Hex);
        engine.is_dirty = false;

        engine.set_view_mode(ViewMode::Hex);
        assert!(!engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::Hex);

        engine.set_view_mode(ViewMode::PlainText);
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::PlainText);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_PLAIN_TEXT);
    }

    #[test]
    fn test_set_transformer_unified_dispatch() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);
        engine.is_dirty = false;

        engine.set_transformer(Box::new(PlainTextTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::PlainText);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_PLAIN_TEXT);

        engine.is_dirty = false;
        engine.set_transformer(Box::new(HexSymbolTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_HEX_SYMBOL);
    }

    #[test]
    fn test_transform_and_proxies() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_transform.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine.transform_active_view(16, 4);
        assert!(!engine.is_dirty);

        let addr_line = engine.active_pane_line(0, 0);
        assert!(addr_line.is_some());

        let hex_line = engine.active_pane_line(1, 0);
        assert!(hex_line.is_some());

        let agent_repr = engine.active_agent_representation();
        assert!(agent_repr.contains("address\thex\tsymbol"));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_handle_signal_slide_and_jump() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_signal.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(16), 16, 2)
            .unwrap();
        assert_eq!(engine.cursor_offset, 16);

        engine
            .handle_signal(
                EngineSignal::RequestSlide {
                    row_delta: 1,
                    byte_delta: 16,
                },
                16,
                2,
            )
            .unwrap();
        assert_eq!(engine.cursor_offset, 32);

        engine
            .handle_signal(EngineSignal::ToggleViewMode, 16, 2)
            .unwrap();
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_jump_to_bottom_viewport_clamping() {
        let root = std::env::temp_dir();
        let content = vec![b'A'; 200];
        let path = create_test_file("engine_test_jump_bottom.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(u64::MAX), 16, 4)
            .unwrap();

        let fv = engine.active_view().unwrap();
        let view_start = fv.viewport_start_offset();

        assert_eq!(view_start, 136);
        assert_eq!(engine.cursor_offset, 199);

        engine.transform_active_view(16, 4);
        assert_eq!(engine.transformer.line_count(), 4);
        for row in 0..4 {
            assert!(engine.active_pane_line(0, row).is_some());
            assert!(engine.active_pane_line(1, row).is_some());
            assert!(engine.active_pane_line(2, row).is_some());
        }

        let _ = std::fs::remove_file(path);
    }
}
