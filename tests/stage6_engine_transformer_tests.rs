use std::fs;
use unicode_width::UnicodeWidthStr;

use hexing_unit::app_config::{AppConfig, HexWidthMode};
use hexing_unit::config::TRANSFORMER_ID_HEX_SYMBOL;
use hexing_unit::engine::FileEngine;
use hexing_unit::transformer::{
    AddressFormat, AddressLayout, HexSymbolTransformer, PlainTextTransformer, ViewTransformer,
};
use hexing_unit::ui::ViewportLayout;

#[test]
fn test_address_layout_breakpoints_and_70x20_zero_clipping() {
    let wide = AddressLayout::for_width(80);
    assert_eq!(wide.format, AddressFormat::Range64);
    assert_eq!(wide.outer_width, 35);

    let med = AddressLayout::for_width(70);
    assert_eq!(med.format, AddressFormat::Single64);
    assert_eq!(med.outer_width, 18);

    let narrow = AddressLayout::for_width(48);
    assert_eq!(narrow.format, AddressFormat::Single32);
    assert_eq!(narrow.outer_width, 10);

    // At 70x20, HexSymbolTransformer must fit all 3 panes with zero clipping and 8 cols/row.
    let mut hex = HexSymbolTransformer::new();
    hex.configure_for_width(70);
    let area = ratatui::layout::Rect::new(0, 0, 70, 20);
    let layout = ViewportLayout::compute(area, &hex);
    assert_eq!(layout.data_panes.len(), 3);
    assert_eq!(layout.data_panes[0].width, 18);
    let total_w: u16 = layout.data_panes.iter().map(|r| r.width).sum();
    assert!(total_w <= 70);
    assert!(layout.data_panes[1].width >= 20);
    assert!(layout.data_panes[2].width >= 10);
    assert_eq!(hex.calculate_cols(70), 8);
}

#[test]
fn test_hex_width_modes_pow2_auto_and_fixed() {
    let pow2 = HexSymbolTransformer::with_width_mode(HexWidthMode::Pow2);
    let auto = HexSymbolTransformer::with_width_mode(HexWidthMode::Auto);
    let fixed = HexSymbolTransformer::with_width_mode(HexWidthMode::Fixed(12));

    // At 120 cols: wide address pane (35) leaves 85 cols. With 2-byte section spacing:
    // cols=18 => hex_outer(62) + symbol_outer(19) = 81 <= 85; cols=20 => 90 > 85.
    assert_eq!(pow2.calculate_cols(120), 16);
    assert_eq!(auto.calculate_cols(120), 18);
    assert_eq!(fixed.calculate_cols(120), 12);

    // Fixed clamps within [1, HARD_MAX_HEX_WIDTH].
    let huge_fixed = HexSymbolTransformer::with_width_mode(HexWidthMode::Fixed(9999));
    assert_eq!(
        huge_fixed.calculate_cols(70),
        hexing_unit::config::HARD_MAX_HEX_WIDTH
    );
    let zero_fixed = HexSymbolTransformer::with_width_mode(HexWidthMode::Fixed(0));
    assert_eq!(zero_fixed.calculate_cols(70), 1);
}

#[test]
fn test_wide_and_zero_width_glyph_clamping_preserves_display_width() {
    let mut hex = HexSymbolTransformer::new();
    // Payload: ASCII 'A' (1 byte), CJK '中' (3 bytes, width 2), Combining acute U+0301 (2 bytes, width 0), Emoji '🦀' (4 bytes, width 2)
    let payload = "A中\u{0301}🦀".as_bytes();
    hex.transform(payload, 16, 0, 0, &[], None).unwrap();

    let symbol_line = hex.get_pane_line(2, 0).expect("symbol line 0");
    // Every byte occupies exactly 1 cell -> display width == payload.len()
    assert_eq!(symbol_line.width(), payload.len());
    // 'A' stays 'A', wide/zero-width lead bytes become '·' (OTHER), continuations become MULTIBYTE_CONT
    assert!(symbol_line.starts_with('A'));
    assert!(symbol_line.contains('·'));
    assert!(!symbol_line.contains('中'));
    assert!(!symbol_line.contains('🦀'));
}

#[test]
fn test_plain_text_transform_bounded_lines_caps_row_count() {
    let mut pt = PlainTextTransformer::new();
    let payload: String = (0..120).map(|i| format!("line-{i}\n")).collect();

    pt.transform_bounded(payload.as_bytes(), 40, 10, 0, 0, &[], None)
        .unwrap();
    assert_eq!(pt.line_count(), 10);
    assert_eq!(pt.get_pane_line(1, 0), Some("line-0"));
    assert_eq!(pt.get_pane_line(1, 9), Some("line-9"));
    assert_eq!(pt.get_pane_line(1, 10), None);
}

#[test]
fn test_focus_and_ambient_navigate_slot_offset_parity_and_bounded_render() {
    let dir = std::env::temp_dir().join(format!("hexing_stage6_test_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let p1 = dir.join("focus.bin");
    let p2 = dir.join("ambient.bin");
    let data1: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let data2: Vec<u8> = b"HELLO_AMBIENT_SLOT_PAYLOAD_"
        .iter()
        .copied()
        .cycle()
        .take(4096)
        .collect();
    fs::write(&p1, &data1).unwrap();
    fs::write(&p2, &data2).unwrap();

    let mut cfg = AppConfig::default();
    cfg.tui.hex_width_mode = HexWidthMode::Auto;
    let mut engine = FileEngine::with_config(dir.clone(), &cfg);
    engine.set_workspace_boundary_enforcement(false);

    let s1 = engine
        .open_slot_with_options(&p1, None, None, None, true)
        .unwrap();
    let s2 = engine
        .open_slot_with_options(&p2, None, None, None, false)
        .unwrap();
    assert_eq!(engine.slots.focus_id(), Some(s1.slot_id));

    // Focus navigation aligns viewport and clamps past EOF
    let (clamped1, len1, was_clamped1) = engine
        .navigate_slot_offset(Some(s1.slot_id), 99999, 16, 8)
        .unwrap();
    assert_eq!(len1, 4096);
    assert_eq!(clamped1, 4095);
    assert!(was_clamped1);
    assert_eq!(engine.cursor_offset, 4095);

    // Ambient navigation clamps & aligns WITHOUT stealing focus
    let (clamped2, len2, was_clamped2) = engine
        .navigate_slot_offset(Some(s2.slot_id), 517, 16, 8)
        .unwrap();
    assert_eq!(len2, 4096);
    assert_eq!(clamped2, 517);
    assert!(!was_clamped2);
    assert_eq!(engine.slots.focus_id(), Some(s1.slot_id));
    assert_eq!(engine.cursor_offset, 4095);
    let slot2 = engine.slots.resolve_target(Some(s2.slot_id)).unwrap();
    assert_eq!(slot2.cursor_offset, 517);
    assert_eq!(slot2.view.viewport_start_offset(), 512);

    // Bounded agent view render succeeds for both focus and ambient slots even with extreme dims
    let (vid1, toon1, stale1) = engine
        .render_slot_agent_view(Some(s1.slot_id), 16, 10000)
        .unwrap();
    assert_eq!(vid1, TRANSFORMER_ID_HEX_SYMBOL);
    assert!(!toon1.is_empty());
    assert!(!stale1);

    let (vid2, toon2, stale2) = engine
        .render_slot_agent_view(Some(s2.slot_id), 16, 4)
        .unwrap();
    assert_eq!(vid2, TRANSFORMER_ID_HEX_SYMBOL);
    assert!(toon2.contains("0000000000000200"));
    assert!(!stale2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_plaintext_bidi_sanitization_wide_wrapping_and_single32_ge_4gib() {
    // 1. Trojan Source U+202E (RLO) and zero-width U+200B must be replaced with '·' in PlainText
    let mut pt = PlainTextTransformer::new();
    let payload = "safe\u{202E}evil\u{200B}ok\n中文字幕\n";
    pt.transform_bounded(payload.as_bytes(), 4, 20, 0, 0, &[], None)
        .unwrap();
    let all_lines: Vec<String> = (0..pt.line_count())
        .filter_map(|i| pt.get_pane_line(1, i).map(String::from))
        .collect();
    let joined = all_lines.join("");
    assert!(!joined.contains('\u{202E}'));
    assert!(!joined.contains('\u{200B}'));
    assert!(joined.contains('·'));
    // Every rendered line must respect the 4-column display width (2 CJK chars == 4 cells)
    for line in &all_lines {
        assert!(
            line.width() <= 4,
            "line {:?} exceeded display width 4 (actual: {})",
            line,
            line.width()
        );
    }

    // 2. Single32 address formatting must emit 8 hex chars (low 32 bits) even at >= 4 GiB
    let narrow = AddressLayout::for_width(48);
    let mut buf = String::new();
    narrow.format_row(&mut buf, 0x1_0000_0040, 16);
    assert_eq!(buf, "00000040");
    assert_eq!(buf.len(), 8);
}

#[test]
fn test_hex_width_mode_preserved_across_view_and_focus_switches_and_focus_dirty_flag() {
    let dir = std::env::temp_dir().join(format!("hexing_stage6_width_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let p1 = dir.join("one.bin");
    let p2 = dir.join("two.bin");
    fs::write(&p1, vec![0xAAu8; 512]).unwrap();
    fs::write(&p2, vec![0xBBu8; 512]).unwrap();

    let mut cfg = AppConfig::default();
    cfg.tui.hex_width_mode = HexWidthMode::Fixed(12);
    let mut engine = FileEngine::with_config(dir.clone(), &cfg);
    engine.set_workspace_boundary_enforcement(false);

    let s1 = engine
        .open_slot_with_options(&p1, None, None, None, true)
        .unwrap();
    let s2 = engine
        .open_slot_with_options(&p2, None, None, None, false)
        .unwrap();
    assert_eq!(engine.transformer.calculate_cols(120), 12);

    // Switching view via PluginManager must preserve HexWidthMode::Fixed(12)
    let pm = hexing_unit::plugin::PluginManager::new();
    pm.set_active_view(hexing_unit::config::TRANSFORMER_ID_PLAIN_TEXT, &mut engine)
        .unwrap();
    pm.set_active_view(TRANSFORMER_ID_HEX_SYMBOL, &mut engine)
        .unwrap();
    assert_eq!(engine.transformer.calculate_cols(120), 12);

    // Focusing an Ambient slot must also preserve HexWidthMode::Fixed(12)
    engine.focus_slot(s2.slot_id).unwrap();
    assert_eq!(engine.transformer.calculate_cols(120), 12);
    engine.focus_slot(s1.slot_id).unwrap();
    assert_eq!(engine.transformer.calculate_cols(120), 12);

    // render_slot_agent_view on Focus slot must mark engine.is_dirty = true
    engine.is_dirty = false;
    let _ = engine
        .render_slot_agent_view(Some(s1.slot_id), 16, 4)
        .unwrap();
    assert!(engine.is_dirty);

    let _ = fs::remove_dir_all(&dir);
}
