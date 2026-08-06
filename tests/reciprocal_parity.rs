//! Reciprocal Parity Validator
//!
//! Guarantees 100% content, coordinate, structural, and layout parity
//! between BAML-TOON tab-delimited agent representations (`get_agent_representation()`)
//! and visual TUI spans (`fill_pane_spans()`).

use hexing_unit::buffered_file::GrepMatch;
use hexing_unit::config::Theme;
use hexing_unit::transformer::{HexSymbolTransformer, PlainTextTransformer, ViewTransformer};
use ratatui::style::Modifier;
use ratatui::text::Span;
use std::path::PathBuf;

mod common;

fn run_hex_parity_test_payload(payload: &[u8], cols: usize, cursor_offset: u64) {
    let theme = Theme::default();
    let sample_matches = vec![GrepMatch {
        file_path: PathBuf::from("test.bin"),
        start: cursor_offset,
        end: cursor_offset.saturating_add(4),
        preview: "match".to_string(),
    }];

    let mut hex = HexSymbolTransformer::new();
    let _ = ViewTransformer::transform(
        &mut hex,
        payload,
        cols,
        0,
        cursor_offset,
        &sample_matches,
        Some(0),
    );

    let line_count = hex.line_count();
    let toon = hex.get_agent_representation();

    if payload.is_empty() || cols == 0 {
        assert_eq!(line_count, 0);
        assert_eq!(toon, "");
        return;
    }

    // 1. Structured Viewport Header Verification
    assert!(
        toon.starts_with("# VIEWPORT: "),
        "BAML-TOON representation missing # VIEWPORT header!"
    );
    let toon_lines: Vec<&str> = toon.lines().collect();

    assert_eq!(
        toon_lines.len(),
        line_count + 2,
        "Line count mismatch between BAML-TOON ({}) and visualizer ({})",
        toon_lines.len(),
        line_count + 2
    );

    assert_eq!(
        toon_lines[1], "address\thex\tsymbol",
        "BAML-TOON table header mismatch"
    );

    // 2. Line-by-Line Content Parity Verification
    let mut scratch: Vec<Span> = Vec::with_capacity(128);

    for r in 0..line_count {
        let p0_line = hex.get_pane_line(0, r).unwrap();
        let p1_line = hex.get_pane_line(1, r).unwrap();
        let p2_line = hex.get_pane_line(2, r).unwrap();

        let expected_row = format!("{}\t{}\t{}", p0_line, p1_line, p2_line);
        assert_eq!(
            toon_lines[r + 2],
            expected_row,
            "Content mismatch on row {}",
            r
        );

        // Verify fill_pane_spans produces identical character content
        for pane_idx in 0..3 {
            hex.fill_pane_spans(pane_idx, r, &theme, &mut scratch);
            let span_text: String = scratch.iter().map(|s| s.content.as_ref()).collect();
            let pane_text = hex.get_pane_line(pane_idx, r).unwrap();
            assert_eq!(
                span_text, pane_text,
                "Span text content mismatch at pane {}, row {}",
                pane_idx, r
            );

            // If cursor is on this row, assert Modifier::REVERSED is present in active cursor span
            if cursor_offset < payload.len() as u64 {
                let row_start_byte = (r * cols) as u64;
                let row_end_byte = ((r + 1) * cols) as u64;
                if cursor_offset >= row_start_byte
                    && cursor_offset < row_end_byte
                    && (pane_idx == 1 || pane_idx == 2)
                {
                    let has_cursor_style = scratch
                        .iter()
                        .any(|s| s.style.add_modifier.contains(Modifier::REVERSED));
                    assert!(
                        has_cursor_style,
                        "Active cursor missing Modifier::REVERSED on pane {}, row {}",
                        pane_idx, r
                    );
                }
            }

            scratch.clear();
        }
    }
}

fn run_plain_parity_test_payload(payload: &[u8], cols: usize, cursor_offset: u64) {
    let theme = Theme::default();
    let mut plain = PlainTextTransformer::new();

    let _ = ViewTransformer::transform(
        &mut plain,
        payload,
        cols,
        0,
        cursor_offset,
        &[],
        None,
    );

    let line_count = plain.line_count();
    let toon = plain.get_agent_representation();

    if payload.is_empty() || cols == 0 {
        assert_eq!(line_count, 0);
        assert_eq!(toon, "");
        return;
    }

    assert!(
        toon.starts_with("# VIEWPORT: "),
        "BAML-TOON representation missing # VIEWPORT header!"
    );

    let toon_lines: Vec<&str> = toon.lines().collect();
    assert_eq!(
        toon_lines.len(),
        line_count + 2,
        "PlainText BAML-TOON line count mismatch"
    );
    assert_eq!(toon_lines[1], "line\tcontent");

    let mut scratch: Vec<Span> = Vec::with_capacity(128);

    for r in 0..line_count {
        let p0_line = plain.get_pane_line(0, r).unwrap();
        let p1_line = plain.get_pane_line(1, r).unwrap();

        let expected_row = format!("{}\t{}", p0_line, p1_line);
        assert_eq!(
            toon_lines[r + 2],
            expected_row,
            "PlainText Content mismatch on row {}",
            r
        );

        for pane_idx in 0..2 {
            plain.fill_pane_spans(pane_idx, r, &theme, &mut scratch);
            let span_text: String = scratch.iter().map(|s| s.content.as_ref()).collect();
            let pane_text = plain.get_pane_line(pane_idx, r).unwrap();
            assert_eq!(
                span_text, pane_text,
                "PlainText Span text content mismatch at pane {}, row {}",
                pane_idx, r
            );
            scratch.clear();
        }
    }
}

#[test]
fn test_reciprocal_parity_100_payload_matrix() {
    // Generate 100 test payload fixtures
    for i in 0..100 {
        let size = (i * 37 + 1) % 512;
        let mut payload = Vec::with_capacity(size);

        match i % 5 {
            0 => {
                // Hex binary payload
                for j in 0..size {
                    payload.push((j % 256) as u8);
                }
            }
            1 => {
                // ASCII text
                for j in 0..size {
                    payload.push(b'A' + ((j % 26) as u8));
                }
            }
            2 => {
                // Multi-line code payload
                let src = "fn main() {\n    println!(\"Hello World!\");\n}\n";
                payload.extend_from_slice(src.as_bytes());
            }
            3 => {
                // Null & control picture heavy payload
                for j in 0..size {
                    payload.push(if j % 2 == 0 { 0x00 } else { 0x09 });
                }
            }
            _ => {
                // Sparse binary payload
                payload.resize(size, 0xFF);
            }
        }

        let cols = if i % 2 == 0 { 16 } else { 32 };
        let cursor_offset = (i * 7) as u64 % (payload.len().max(1) as u64);

        run_hex_parity_test_payload(&payload, cols, cursor_offset);
        run_plain_parity_test_payload(&payload, cols, cursor_offset);
    }
}
