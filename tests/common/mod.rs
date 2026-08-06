#![allow(dead_code)]

//! Common test helpers, fixtures, and utilities for integration tests.

use std::path::PathBuf;
use hexing_unit::buffered_file::GrepMatch;
use hexing_unit::config::Theme;

/// Creates a test byte payload filled with repeating ASCII/binary sequences.
pub fn create_test_payload(size: usize) -> Vec<u8> {
    let mut payload = Vec::with_capacity(size);
    for i in 0..size {
        payload.push((i % 256) as u8);
    }
    payload
}

/// Creates sample grep matches for search testing.
pub fn create_sample_matches() -> Vec<GrepMatch> {
    vec![
        GrepMatch {
            file_path: PathBuf::from("test.bin"),
            start: 10,
            end: 20,
            preview: "0123456789".to_string(),
        },
        GrepMatch {
            file_path: PathBuf::from("test.bin"),
            start: 50,
            end: 60,
            preview: "abcdefghij".to_string(),
        },
    ]
}

/// Returns a default Theme instance.
pub fn create_default_theme() -> Theme {
    Theme::default()
}
