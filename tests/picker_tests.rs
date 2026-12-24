//! Picker, UI layout, derived-slot safe preview, and staged cross-slot jump tests.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hexing_unit::backing::BackingKind;
use hexing_unit::buffered_file::HexSymbolTransformer;
use hexing_unit::config::{AppAction, TuiRuntimeConfig, InputMode, PickerConfig, Theme, ViewMode};
use hexing_unit::cross_slot::CrossSlotMatch;
use hexing_unit::engine::FileEngine;
use hexing_unit::picker::{PickerComponent, PickerItem};
use hexing_unit::search::GrepMatch;
use hexing_unit::slots::{SlotId, SlotMetadata, SlotOrigin};
use hexing_unit::transformer::ViewTransformer;
use hexing_unit::ui::{
    compute_pane_constraints, AppContext, AppLayer, AppSignal, Component, HexViewComponent,
    ViewComponent, UIApp, ViewportLayout,
};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Rect};
use ratatui::Terminal;

#[test]
fn test_picker_item_helpers() {
    let base = Path::new("/workspace");
    let file_item = PickerItem::File {
        path: PathBuf::from("src/picker.rs"),
        relative_display: "src/picker.rs".to_string(),
    };

    assert_eq!(
        file_item.target_path(base),
        Some(PathBuf::from("/workspace/src/picker.rs"))
    );
    assert_eq!(file_item.display_string(), "src/picker.rs");
    assert_eq!(file_item.highlight_range(), None);
    assert!(!file_item.is_sentinel());

    let sentinel_item = PickerItem::File {
        path: PathBuf::new(),
        relative_display: "▲ Load Previous".to_string(),
    };
    assert!(sentinel_item.is_sentinel());
    assert_eq!(sentinel_item.display_string(), "▲ Load Previous");

    let grep_match = GrepMatch {
        file_path: PathBuf::from("/workspace/foo.txt"),
        start: 100,
        end: 110,
        preview: "match".to_string(),
    };
    let grep_item = PickerItem::GrepMatch(grep_match);
    assert_eq!(
        grep_item.target_path(base),
        Some(PathBuf::from("/workspace/foo.txt"))
    );
    assert_eq!(grep_item.display_string(), "[0x00000064] match");
    assert_eq!(grep_item.highlight_range(), Some((100, 110)));
    assert!(!grep_item.is_sentinel());

    let view_item = PickerItem::View {
        id: "core.hex_symbol".to_string(),
        name: "Hex View".to_string(),
    };
    assert_eq!(view_item.target_path(base), None);
}

#[test]
fn test_picker_grep_matches_init_and_navigation() {
    let matches = vec![
        GrepMatch {
            file_path: PathBuf::from("/workspace/foo.txt"),
            start: 100,
            end: 110,
            preview: "match 1".to_string(),
        },
        GrepMatch {
            file_path: PathBuf::from("/workspace/foo.txt"),
            start: 200,
            end: 210,
            preview: "match 2".to_string(),
        },
    ];

    let mut picker = PickerComponent::new_grep_matches(
        matches,
        "query".to_string(),
        true,
        true,
        Box::new(HexSymbolTransformer::default()),
        &PickerConfig::default(),
    );
    assert_eq!(picker.items.len(), 4);
    assert!(picker.items[0].is_sentinel());
    assert!(picker.items[3].is_sentinel());
    assert_eq!(picker.cursor, 1);

    let mut signals = Vec::new();
    let mut input_mode = InputMode::Normal;
    let mut ctx = AppContext {
        cols: 80,
        rows: 24,
        input_mode: &mut input_mode,
        signals: &mut signals,
    };

    picker
        .handle_action(&AppAction::MoveCursorDown, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 2);
    picker
        .handle_action(&AppAction::MoveCursorDown, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 3);
    picker
        .handle_action(&AppAction::MoveCursorDown, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 3);

    picker
        .handle_action(&AppAction::MoveCursorUp, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 2);
    picker
        .handle_action(&AppAction::MoveCursorUp, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 1);
    picker
        .handle_action(&AppAction::MoveCursorUp, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 0);
    picker
        .handle_action(&AppAction::MoveCursorUp, &mut ctx)
        .unwrap();
    assert_eq!(picker.cursor, 0);
}

#[test]
fn test_picker_selection_signals() {
    let matches = vec![GrepMatch {
        file_path: PathBuf::from("/workspace/foo.txt"),
        start: 100,
        end: 110,
        preview: "match 1".to_string(),
    }];

    let mut picker = PickerComponent::new_grep_matches(
        matches,
        "query".to_string(),
        true,
        true,
        Box::new(HexSymbolTransformer::default()),
        &PickerConfig::default(),
    );
    let mut signals = Vec::new();

    picker.cursor = 0;
    {
        let mut input_mode = InputMode::Normal;
        let mut ctx = AppContext {
            cols: 80,
            rows: 24,
            input_mode: &mut input_mode,
            signals: &mut signals,
        };
        picker
            .handle_action(&AppAction::ConfirmSelection, &mut ctx)
            .unwrap();
    }
    assert!(signals
        .iter()
        .any(|s| matches!(s, AppSignal::LoadMoreGrepMatches(false))));
    assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
    signals.clear();

    picker.cursor = 2;
    {
        let mut input_mode = InputMode::Normal;
        let mut ctx = AppContext {
            cols: 80,
            rows: 24,
            input_mode: &mut input_mode,
            signals: &mut signals,
        };
        picker
            .handle_action(&AppAction::ConfirmSelection, &mut ctx)
            .unwrap();
    }
    assert!(signals
        .iter()
        .any(|s| matches!(s, AppSignal::LoadMoreGrepMatches(true))));
    assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
    signals.clear();

    picker.cursor = 1;
    {
        let mut input_mode = InputMode::Normal;
        let mut ctx = AppContext {
            cols: 80,
            rows: 24,
            input_mode: &mut input_mode,
            signals: &mut signals,
        };
        picker
            .handle_action(&AppAction::ConfirmSelection, &mut ctx)
            .unwrap();
    }
    assert!(signals
        .iter()
        .any(|s| matches!(s, AppSignal::LoadFileAtOffset(_, 100))));
    assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
}

#[test]
fn test_picker_preview_polymorphic_column_calculation_and_rendering() {
    let path = std::env::temp_dir().join("test_picker_preview_ext.txt");
    {
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"Hexing Unit Picker Preview Content Test")
            .unwrap();
    }

    let matches = vec![GrepMatch {
        file_path: path.clone(),
        start: 0,
        end: 10,
        preview: "Hexing Unit".to_string(),
    }];

    let mut picker = PickerComponent::new_grep_matches(
        matches,
        "Hexing".to_string(),
        false,
        false,
        Box::new(HexSymbolTransformer::default()),
        &PickerConfig::default(),
    );

    let backend = TestBackend::new(120, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut frame = terminal.get_frame();

    picker.render(&mut frame, &Theme::default(), &PickerConfig::default());

    let preview_cols = picker.preview_transformer.calculate_cols(40);
    assert!(preview_cols >= 1);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_theme_and_cursor_rendering() {
    let path = std::env::temp_dir().join("test_theme_cursor_ext.bin");
    {
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"0123456789ABCDEF").unwrap();
    }

    let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
    engine.open_file(&path).unwrap();
    engine.cursor_offset = 5;

    let area = Rect::new(0, 0, 110, 24);
    let layout = ViewportLayout::compute(area, engine.transformer.as_ref());

    engine.transform_active_view(layout.cols, layout.rows);

    let backend = TestBackend::new(110, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut frame = terminal.get_frame();
    let buf = frame.buffer_mut();

    let theme = Theme::default();
    let hex_component = HexViewComponent::default();
    hex_component.render_data_area(buf, &layout, &engine, &theme);

    assert!(layout.data_panes.len() >= 2);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_exact_cell_layout_alignment() {
    let hex_transformer = HexSymbolTransformer::new();
    let widths = hex_transformer.pane_widths(16);
    assert_eq!(widths, vec![33, 54, 16]);

    let constraints = compute_pane_constraints(&hex_transformer, 16);
    assert_eq!(constraints[0], Constraint::Length(35));
    assert_eq!(constraints[1], Constraint::Length(55));
    assert_eq!(constraints[2], Constraint::Min(17));
}

#[test]
fn test_view_switcher_picker_modal() {
    let path = std::env::temp_dir().join("test_modal_switcher_ext.bin");
    {
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"sample binary content").unwrap();
    }

    let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
    engine.open_file(&path).unwrap();

    let config = TuiRuntimeConfig::default();
    let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

    let available = app.plugin_manager.available_views();
    assert!(!available.is_empty());
    assert!(available
        .iter()
        .any(|v| v.id == hexing_unit::config::TRANSFORMER_ID_HEX_SYMBOL));
    assert!(available
        .iter()
        .any(|v| v.id == hexing_unit::config::TRANSFORMER_ID_PLAIN_TEXT));

    app.dispatch_action(AppAction::ToggleViewMode).unwrap();
    assert!(matches!(app.layers.last(), Some(AppLayer::FuzzyFinder(_))));

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_cross_slot_match_picker_item_and_derived_safe_preview() {
    let derived_meta = SlotMetadata {
        id: SlotId(3),
        focused: false,
        path: PathBuf::from("derived://s3/decompressed.bin"),
        backing: BackingKind::HeapSnapshot,
        file_size: 256,
        cursor_offset: 32,
        view_id: hexing_unit::config::TRANSFORMER_ID_HEX_SYMBOL.to_string(),
        ram_bytes: 256,
        pinned_bytes: 0,
        pin_count: 0,
        stale: false,
        is_derived: true,
        origin: Some(SlotOrigin {
            source_slot: Some(SlotId(1)),
            source_range: None,
            producer: "plugin.gzip".to_string(),
        }),
        pins: Vec::new(),
    };
    let derived_slot_item = PickerItem::Slot(derived_meta.clone());
    assert_eq!(derived_slot_item.target_path(Path::new(".")), None);

    let cs_derived = CrossSlotMatch {
        slot_id: SlotId(3),
        matched: GrepMatch {
            file_path: PathBuf::from("derived://s3/decompressed.bin"),
            start: 64,
            end: 70,
            preview: "MAGIC!".to_string(),
        },
    };
    let mut picker = PickerComponent::new_cross_slot_matches(
        vec![cs_derived],
        "MAGIC!".to_string(),
        Box::new(HexSymbolTransformer::default()),
        &PickerConfig::default(),
    );
    assert_eq!(picker.items[0].target_path(Path::new(".")), None);
    assert_eq!(picker.items[0].highlight_range(), Some((64, 70)));
    assert_eq!(
        picker.items[0].display_string(),
        "[s3] [0x00000040] MAGIC!"
    );

    // Render picker preview and verify no red "Permission Denied" error text appears
    let backend = TestBackend::new(160, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut frame = terminal.get_frame();
    picker.render(&mut frame, &Theme::default(), &PickerConfig::default());
    let rendered: String = frame
        .buffer_mut()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(!rendered.contains("Permission Denied"));
    assert!(rendered.contains("Derived Slot Match"));

    // Confirming selection emits JumpToSlotOffset(s3, 64) + PopLayer
    let mut signals = Vec::new();
    let mut input_mode = InputMode::Insert;
    let mut ctx = AppContext {
        cols: 80,
        rows: 24,
        input_mode: &mut input_mode,
        signals: &mut signals,
    };
    picker
        .handle_action(&AppAction::ConfirmSelection, &mut ctx)
        .unwrap();
    assert!(signals
        .iter()
        .any(|s| matches!(s, AppSignal::JumpToSlotOffset(SlotId(3), 64))));
    assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));

    // Also render derived Slot item preview cleanly without Permission Denied
    let mut slot_picker = PickerComponent::new_slot_switcher(
        vec![derived_meta],
        Box::new(HexSymbolTransformer::default()),
        &PickerConfig::default(),
    );
    let backend2 = TestBackend::new(160, 40);
    let mut terminal2 = Terminal::new(backend2).unwrap();
    let mut frame2 = terminal2.get_frame();
    slot_picker.render(&mut frame2, &Theme::default(), &PickerConfig::default());
    let rendered2: String = frame2
        .buffer_mut()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(!rendered2.contains("Permission Denied"));
    assert!(rendered2.contains("Derived Slot"));
}

#[test]
fn test_ui_jump_to_slot_offset_staging_and_cross_mode_switch() {
    let dir = std::env::temp_dir().join("hexing_ui_jump_slot_offset");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("slot1.bin");
    std::fs::write(&f1, vec![b'A'; 512]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&f1).unwrap();
    engine.set_view_mode(ViewMode::Hex);

    // Open a derived ambient slot s2 and give it PlainText view mode
    let opened = engine
        .open_derived_slot(
            "decoded.txt",
            Arc::new(b"0123456789abcdef\nLINE2_NEEDLE_HERE\n".repeat(10)),
            SlotOrigin {
                source_slot: Some(SlotId(1)),
                source_range: None,
                producer: "test.decoder".to_string(),
            },
            false,
        )
        .unwrap();
    let s2 = opened.slot_id;
    engine
        .slots
        .set_slot_transformer(
            s2,
            Box::new(hexing_unit::buffered_file::PlainTextTransformer::new()),
        )
        .unwrap();

    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 100, 24));
    assert_eq!(app.engine.slots.focus_id(), Some(SlotId(1)));
    assert_eq!(app.engine.view_mode, ViewMode::Hex);

    // Stage JumpToSlotOffset(s2, 120)
    app.handle_signal(AppSignal::JumpToSlotOffset(s2, 120), 16, 20)
        .unwrap();
    let pending = app
        .pending_signal
        .take()
        .expect("JumpToSlotOffset must stage as a pending heavy signal");
    assert!(matches!(pending, AppSignal::JumpToSlotOffset(id, 120) if id == s2));

    // Execute staged signal: switches focus to s2, switches view layer to PlainText, jumps to 120
    app.execute_pending_signal(pending).unwrap();
    assert_eq!(app.engine.slots.focus_id(), Some(s2));
    assert_eq!(app.engine.view_mode, ViewMode::PlainText);
    assert_eq!(app.engine.cursor_offset, 120);
    if let Some(AppLayer::View(lv)) = app.layers.first() {
        assert_eq!(
            lv.component.view_id(),
            hexing_unit::config::TRANSFORMER_ID_PLAIN_TEXT
        );
    } else {
        panic!("Expected View base layer after JumpToSlotOffset");
    }

    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn test_derived_grep_match_confirm_and_slot_origin_preview() {
    let derived_match = GrepMatch {
        file_path: PathBuf::from("derived://s2/section.text"),
        start: 128,
        end: 132,
        preview: "ELF!".to_string(),
    };
    let cfg = PickerConfig::default();
    let mut picker = PickerComponent::new_grep_matches(
        vec![derived_match],
        "ELF!".to_string(),
        false,
        false,
        Box::new(HexSymbolTransformer::default()),
        &cfg,
    );
    let mut signals = Vec::new();
    let mut input_mode = InputMode::Insert;
    let mut ctx = AppContext {
        cols: 80,
        rows: 24,
        input_mode: &mut input_mode,
        signals: &mut signals,
    };
    picker
        .handle_action(&AppAction::ConfirmSelection, &mut ctx)
        .unwrap();
    assert!(signals
        .iter()
        .any(|s| matches!(s, AppSignal::JumpToOffset(128))));
    assert!(
        !signals
            .iter()
            .any(|s| matches!(s, AppSignal::LoadFileAtOffset(_, _))),
        "Confirming a derived GrepMatch must NEVER emit LoadFileAtOffset"
    );

    // Derived PickerItem::Slot renders origin provenance (Producer & Source Slot)
    let meta = SlotMetadata {
        id: SlotId(4),
        focused: false,
        path: PathBuf::from("derived://s4/inflated.bin"),
        backing: BackingKind::HeapSnapshot,
        file_size: 128,
        cursor_offset: 0,
        view_id: hexing_unit::config::TRANSFORMER_ID_HEX_SYMBOL.to_string(),
        ram_bytes: 128,
        pinned_bytes: 0,
        pin_count: 0,
        stale: false,
        is_derived: true,
        origin: Some(SlotOrigin {
            source_slot: Some(SlotId(1)),
            source_range: None,
            producer: "plugin.zlib".to_string(),
        }),
        pins: Vec::new(),
    };
    let mut slot_picker = PickerComponent::new_slot_switcher(
        vec![meta],
        Box::new(HexSymbolTransformer::default()),
        &cfg,
    );
    let backend = TestBackend::new(160, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut frame = terminal.get_frame();
    slot_picker.render(&mut frame, &Theme::default(), &cfg);
    let rendered: String = frame
        .buffer_mut()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("plugin.zlib"));
    assert!(rendered.contains("s1"));
}
