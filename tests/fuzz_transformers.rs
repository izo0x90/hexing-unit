//! Stateful Property-Based Fuzzing Suite
//!
//! Exposes `ViewTransformer` implementations (`HexSymbolTransformer`, `PlainTextTransformer`)
//! to generated input vectors and multi-step action sequences to guarantee zero panics,
//! zero arithmetic overflows, zero index out-of-bounds, and strict memory safety.

use hexing_unit::buffered_file::GrepMatch;
use hexing_unit::config::Theme;
use hexing_unit::transformer::{HexSymbolTransformer, PlainTextTransformer, ViewTransformer};
use proptest::prelude::*;
use ratatui::text::Span;
use std::path::PathBuf;

mod common;

prop_compose! {
    fn arb_grep_match()(
        start in 0..10_000u64,
        len in 0..100u64,
    ) -> GrepMatch {
        GrepMatch {
            file_path: PathBuf::from("fuzz_target.bin"),
            start,
            end: start.saturating_add(len),
            preview: "fuzz_match".to_string(),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn fuzz_hex_symbol_transformer_transform(
        bytes in prop::collection::vec(any::<u8>(), 0..4096),
        cols in prop_oneof![Just(0), Just(1), 2..128usize, Just(1024)],
        start_offset in prop_oneof![0..100_000u64, (u64::MAX - 10_000)..u64::MAX],
        cursor_offset in prop_oneof![0..100_000u64, Just(u64::MAX)],
        matches in prop::collection::vec(arb_grep_match(), 0..5),
        active_match_idx in prop_oneof![Just(None), Just(Some(0)), Just(Some(999))],
    ) {
        let theme = Theme::default();
        let mut transformer = HexSymbolTransformer::new();

        // 1. Invariant: transform() must never panic or overflow
        let _ = ViewTransformer::transform(
            &mut transformer,
            &bytes,
            cols,
            start_offset,
            cursor_offset,
            &matches,
            active_match_idx,
        );

        let line_count = transformer.line_count();

        // 2. Invariant: Span length parity against get_pane_line
        let mut scratch: Vec<Span> = Vec::with_capacity(256);
        for pane_idx in 0..transformer.panes().len() {
            for line_idx in 0..line_count {
                if let Some(expected_line) = transformer.get_pane_line(pane_idx, line_idx) {
                    transformer.fill_pane_spans(pane_idx, line_idx, &theme, &mut scratch);
                    let span_len: usize = scratch.iter().map(|s| s.content.chars().count()).sum();
                    let expected_char_len = expected_line.chars().count();
                    prop_assert_eq!(
                        span_len, expected_char_len,
                        "Span character length mismatch at pane {}, line {}",
                        pane_idx, line_idx
                    );
                    scratch.clear();
                }
            }
        }

        // 3. Invariant: Official TOON v4.4 round-trip & row-count parity
        let agent_rep = transformer.get_agent_representation();
        if line_count > 0 {
            let has_active_match = active_match_idx.and_then(|i| matches.get(i)).is_some();
            let header_lines = if has_active_match { 8 } else { 4 };
            let toon_lines = agent_rep.lines().count();
            prop_assert_eq!(
                toon_lines, line_count + header_lines,
                "TOON v4.4 line count mismatch! expected {}, got {}",
                line_count + header_lines, toon_lines
            );
            let decoded: serde_json::Value = toon_format::decode_default(agent_rep)
                .expect("Fuzzed HexSymbolTransformer output must decode as valid TOON v4.4");
            prop_assert_eq!(decoded["rows"].as_array().map(Vec::len), Some(line_count));
        }
    }

    #[test]
    fn fuzz_plain_text_transformer_transform(
        bytes in prop::collection::vec(any::<u8>(), 0..4096),
        cols in prop_oneof![Just(0), Just(1), 2..128usize, Just(1024)],
        start_offset in prop_oneof![0..100_000u64, (u64::MAX - 10_000)..u64::MAX],
        cursor_offset in prop_oneof![0..100_000u64, Just(u64::MAX)],
        matches in prop::collection::vec(arb_grep_match(), 0..5),
        active_match_idx in prop_oneof![Just(None), Just(Some(0)), Just(Some(999))],
    ) {
        let theme = Theme::default();
        let mut transformer = PlainTextTransformer::new();

        // 1. Invariant: transform() must never panic or overflow
        let _ = ViewTransformer::transform(
            &mut transformer,
            &bytes,
            cols,
            start_offset,
            cursor_offset,
            &matches,
            active_match_idx,
        );

        let line_count = transformer.line_count();

        // 2. Invariant: Span length parity against get_pane_line
        let mut scratch: Vec<Span> = Vec::with_capacity(256);
        for pane_idx in 0..transformer.panes().len() {
            for line_idx in 0..line_count {
                if let Some(expected_line) = transformer.get_pane_line(pane_idx, line_idx) {
                    transformer.fill_pane_spans(pane_idx, line_idx, &theme, &mut scratch);
                    let span_len: usize = scratch.iter().map(|s| s.content.chars().count()).sum();
                    let expected_char_len = expected_line.chars().count();
                    prop_assert_eq!(
                        span_len, expected_char_len,
                        "Span character length mismatch at pane {}, line {}",
                        pane_idx, line_idx
                    );
                    scratch.clear();
                }
            }
        }

        // 3. Invariant: Official TOON v4.4 round-trip & row-count parity
        let agent_rep = transformer.get_agent_representation();
        if line_count > 0 {
            let has_active_match = active_match_idx.and_then(|i| matches.get(i)).is_some();
            let header_lines = if has_active_match { 8 } else { 4 };
            let toon_lines = agent_rep.lines().count();
            prop_assert_eq!(
                toon_lines, line_count + header_lines,
                "TOON v4.4 line count mismatch! expected {}, got {}",
                line_count + header_lines, toon_lines
            );
            let decoded: serde_json::Value = toon_format::decode_default(agent_rep)
                .expect("Fuzzed PlainTextTransformer output must decode as valid TOON v4.4");
            prop_assert_eq!(decoded["rows"].as_array().map(Vec::len), Some(line_count));
        }
    }
}
