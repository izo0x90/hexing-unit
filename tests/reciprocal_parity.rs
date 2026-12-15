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

    // 1. Structured TOON v4.4 Viewport Verification via official toon-format oracle
    assert!(
        toon.starts_with("start_offset: "),
        "TOON v4.4 representation missing start_offset header!"
    );
    let decoded: serde_json::Value =
        toon_format::decode_default(toon).expect("Hex viewport must decode as valid TOON v4.4");
    let toon_rows = decoded["rows"]
        .as_array()
        .expect("TOON v4.4 viewport missing rows array");
    assert_eq!(
        toon_rows.len(),
        line_count,
        "Row count mismatch between TOON v4.4 ({}) and visualizer ({})",
        toon_rows.len(),
        line_count
    );

    // 2. Line-by-Line Content Parity Verification
    let mut scratch: Vec<Span> = Vec::with_capacity(128);

    for (r, row) in toon_rows.iter().enumerate().take(line_count) {
        let p0_line = hex.get_pane_line(0, r).unwrap();
        let p1_line = hex.get_pane_line(1, r).unwrap();
        let p2_line = hex.get_pane_line(2, r).unwrap();

        assert_eq!(row["address"].as_str().unwrap(), p0_line, "Address mismatch on row {}", r);
        assert_eq!(row["hex"].as_str().unwrap(), p1_line, "Hex mismatch on row {}", r);
        assert_eq!(row["symbol"].as_str().unwrap(), p2_line, "Symbol mismatch on row {}", r);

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
        toon.starts_with("start_offset: "),
        "PlainText TOON v4.4 representation missing start_offset header!"
    );
    let decoded: serde_json::Value = toon_format::decode_default(toon)
        .expect("PlainText viewport must decode as valid TOON v4.4");
    let toon_rows = decoded["rows"]
        .as_array()
        .expect("PlainText TOON v4.4 viewport missing rows array");
    assert_eq!(
        toon_rows.len(),
        line_count,
        "PlainText TOON v4.4 row count mismatch"
    );

    let mut scratch: Vec<Span> = Vec::with_capacity(128);

    for (r, row) in toon_rows.iter().enumerate().take(line_count) {
        let p0_line = plain.get_pane_line(0, r).unwrap();
        let p1_line = plain.get_pane_line(1, r).unwrap();

        assert_eq!(
            row["line"].as_str().unwrap(),
            p0_line,
            "PlainText line mismatch on row {}",
            r
        );
        assert_eq!(
            row["content"].as_str().unwrap(),
            p1_line,
            "PlainText content mismatch on row {}",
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
