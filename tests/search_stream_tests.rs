//! Integration tests for 2-path directional streaming SIMD search (`search_stream`),
//! backing truncation safety, transactional slot eviction, and engine search semantics.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hexing_unit::backing::{BackingConfig, BackingKind, BackingMode, FileBacking};
use hexing_unit::search::{ParsedSearchQuery, QueryMode};
use hexing_unit::search_stream::{
    format_stream_match_offsets, stream_search, stream_search_with_mode, SearchBudget,
    SearchDirection, SearchStopReason,
};

fn write_temp_file(name: &str, bytes: &[u8]) -> PathBuf {
    let path = std::env::temp_dir().join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(bytes).unwrap();
    path
}

#[test]
fn test_all_three_backing_modes_produce_identical_forward_and_backward_matches() {
    let mut data = vec![b'.'; 10_000];
    let offsets = [12usize, 1020, 2045, 4093, 7500, 9980];
    for &off in &offsets {
        data[off..off + 8].copy_from_slice(b"SIG_DEAD");
    }
    let path = write_temp_file("hexing_stream_modes.bin", &data);
    let cancel = Arc::new(AtomicBool::new(false));
    let budget = SearchBudget {
        max_matches: 20,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: 1024,
        overlap_bytes: 64,
        include_preview: true,
    };

    let expected: Vec<(u64, u64)> = offsets.iter().map(|&o| (o as u64, o as u64 + 8)).collect();
    for mode in [
        BackingMode::Snapshot,
        BackingMode::Mmap,
        BackingMode::PagedPread,
    ] {
        let backing = FileBacking::open(
            &path,
            &BackingConfig {
                mode,
                ..Default::default()
            },
        )
        .unwrap();
        let mut h_fwd = backing.read_handle();
        let fwd = stream_search(
            &mut h_fwd,
            &path,
            "SIG_DEAD",
            0,
            SearchDirection::Forward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        assert!(fwd.done);
        assert_eq!(fwd.stop_reason, SearchStopReason::Eof);
        assert_eq!(format_stream_match_offsets(&fwd), expected);
        assert!(fwd.matches.iter().all(|m| m.preview.contains("SIG_DEAD")));

        let mut h_bwd = backing.read_handle();
        let bwd = stream_search(
            &mut h_bwd,
            &path,
            "SIG_DEAD",
            data.len() as u64,
            SearchDirection::Backward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        assert!(bwd.done);
        assert_eq!(bwd.stop_reason, SearchStopReason::Bof);
        assert_eq!(format_stream_match_offsets(&bwd), expected);
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_resumable_forward_and_backward_slices_exact_across_boundaries() {
    let mut data = vec![b'x'; 2048];
    let offsets = [0usize, 252, 509, 765, 1021, 1533, 2040];
    for &off in &offsets {
        data[off..off + 8].copy_from_slice(b"BOUNDARY");
    }
    let path = write_temp_file("hexing_stream_resume.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let budget = SearchBudget {
        max_matches: 2,
        max_scan_bytes: 512,
        timeout_ms: 0,
        chunk_bytes: 256,
        overlap_bytes: 32,
        include_preview: true,
    };

    let mut collected_fwd = Vec::new();
    let mut cursor = Some(0u64);
    let mut calls = 0;
    while let Some(off) = cursor {
        calls += 1;
        assert!(calls < 32, "forward resume loop did not terminate");
        let mut h = backing.read_handle();
        let res = stream_search(
            &mut h,
            &path,
            "BOUNDARY",
            off,
            SearchDirection::Forward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        collected_fwd.extend(format_stream_match_offsets(&res));
        cursor = if res.done { None } else { res.next_offset };
    }
    let expected: Vec<(u64, u64)> = offsets.iter().map(|&o| (o as u64, o as u64 + 8)).collect();
    assert_eq!(collected_fwd, expected);

    let mut collected_bwd = Vec::new();
    let mut bwd_cursor = Some(data.len() as u64);
    let mut bwd_calls = 0;
    while let Some(off) = bwd_cursor {
        bwd_calls += 1;
        assert!(bwd_calls < 32, "backward resume loop did not terminate");
        let mut h = backing.read_handle();
        let res = stream_search(
            &mut h,
            &path,
            "BOUNDARY",
            off,
            SearchDirection::Backward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        collected_bwd.extend(format_stream_match_offsets(&res));
        bwd_cursor = if res.done { None } else { res.next_offset };
    }
    collected_bwd.sort();
    assert_eq!(collected_bwd, expected);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_forward_small_budget_rem_lte_overlap_no_dropped_matches() {
    let mut data = vec![b'.'; 2000];
    // Place matches right across the 400, 800, 1200, 1600 slice boundaries where rem (400) <= overlap (512)
    let offsets = [396usize, 796, 1196, 1596, 1990];
    for &off in &offsets {
        data[off..off + 8].copy_from_slice(b"STRADDLE");
    }
    let path = write_temp_file("hexing_stream_small_budget_overlap.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let budget = SearchBudget {
        max_matches: 50,
        max_scan_bytes: 400,
        timeout_ms: 0,
        chunk_bytes: 1024,
        overlap_bytes: 512,
        include_preview: false,
    };

    let mut found = Vec::new();
    let mut cursor = Some(0u64);
    let mut slices = 0;
    while let Some(off) = cursor {
        slices += 1;
        assert!(slices < 32);
        let mut h = backing.read_handle();
        let res = stream_search(
            &mut h,
            &path,
            "STRADDLE",
            off,
            SearchDirection::Forward,
            budget,
            &cancel,
            None,
        )
        .unwrap();
        found.extend(format_stream_match_offsets(&res));
        cursor = if res.done { None } else { res.next_offset };
    }
    let expected: Vec<(u64, u64)> = offsets.iter().map(|&o| (o as u64, o as u64 + 8)).collect();
    assert_eq!(found, expected);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_mid_scan_cancellation_forward_and_backward_exact_resume() {
    let mut data = vec![b'.'; 4096];
    let offsets = [100usize, 1200, 2300, 3500];
    for &off in &offsets {
        data[off..off + 6].copy_from_slice(b"CANCEL");
    }
    let path = write_temp_file("hexing_stream_mid_cancel.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let budget = SearchBudget {
        max_matches: 50,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: 1024,
        overlap_bytes: 64,
        include_preview: false,
    };
    let expected: Vec<(u64, u64)> = offsets.iter().map(|&o| (o as u64, o as u64 + 6)).collect();

    // Forward mid-scan cancel after chunk 1, then resume
    let cancel_fwd = Arc::new(AtomicBool::new(false));
    let cancel_fwd_cb = Arc::clone(&cancel_fwd);
    let mut fwd_cb = |_scanned: u64, _total: u64| {
        cancel_fwd_cb.store(true, Ordering::Release);
    };
    let mut h1 = backing.read_handle();
    let part1 = stream_search(
        &mut h1,
        &path,
        "CANCEL",
        0,
        SearchDirection::Forward,
        budget,
        &cancel_fwd,
        Some(&mut fwd_cb),
    )
    .unwrap();
    assert_eq!(part1.stop_reason, SearchStopReason::Cancelled);
    assert!(!part1.done);
    let resume_fwd = part1.next_offset.expect("cancelled forward must yield next_offset");
    assert_eq!(part1.scanned_to, resume_fwd);

    let no_cancel = Arc::new(AtomicBool::new(false));
    let mut h2 = backing.read_handle();
    let part2 = stream_search(
        &mut h2,
        &path,
        "CANCEL",
        resume_fwd,
        SearchDirection::Forward,
        budget,
        &no_cancel,
        None,
    )
    .unwrap();
    assert!(part2.done);
    let mut combined_fwd = format_stream_match_offsets(&part1);
    combined_fwd.extend(format_stream_match_offsets(&part2));
    assert_eq!(combined_fwd, expected);

    // Backward mid-scan cancel after chunk 1, then resume
    let cancel_bwd = Arc::new(AtomicBool::new(false));
    let cancel_bwd_cb = Arc::clone(&cancel_bwd);
    let mut bwd_cb = |_scanned: u64, _total: u64| {
        cancel_bwd_cb.store(true, Ordering::Release);
    };
    let mut h3 = backing.read_handle();
    let bpart1 = stream_search(
        &mut h3,
        &path,
        "CANCEL",
        data.len() as u64,
        SearchDirection::Backward,
        budget,
        &cancel_bwd,
        Some(&mut bwd_cb),
    )
    .unwrap();
    assert_eq!(bpart1.stop_reason, SearchStopReason::Cancelled);
    assert!(!bpart1.done);
    let resume_bwd = bpart1.next_offset.expect("cancelled backward must yield next_offset");
    assert_eq!(bpart1.scanned_from, resume_bwd);

    let mut h4 = backing.read_handle();
    let bpart2 = stream_search(
        &mut h4,
        &path,
        "CANCEL",
        resume_bwd,
        SearchDirection::Backward,
        budget,
        &no_cancel,
        None,
    )
    .unwrap();
    assert!(bpart2.done);
    let mut combined_bwd = format_stream_match_offsets(&bpart1);
    combined_bwd.extend(format_stream_match_offsets(&bpart2));
    combined_bwd.sort();
    assert_eq!(combined_bwd, expected);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_timeout_budget_enforced_deterministically() {
    let data = vec![b'T'; 8192];
    let path = write_temp_file("hexing_stream_timeout.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut cb = |_scanned: u64, _total: u64| {
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let mut h = backing.read_handle();
    let res = stream_search(
        &mut h,
        &path,
        "NEVER_MATCH",
        0,
        SearchDirection::Forward,
        SearchBudget {
            max_matches: 10,
            max_scan_bytes: 0,
            timeout_ms: 2,
            chunk_bytes: 1024,
            overlap_bytes: 64,
            include_preview: false,
        },
        &cancel,
        Some(&mut cb),
    )
    .unwrap();
    assert_eq!(res.stop_reason, SearchStopReason::Budget);
    assert!(!res.done);
    assert!(res.next_offset.is_some());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_anchored_zero_length_multiline_and_query_mode_text_hex() {
    let text = b"hello world\nfoo\nbar baz\n41 42 literal\n\x00\x01\xde\xad\xbe\xef\nhello again\n";
    let path = write_temp_file("hexing_stream_regex_edge.bin", text);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let small_budget = SearchBudget {
        max_matches: 100,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: 16,
        overlap_bytes: 6,
        include_preview: false,
    };

    // 1. Anchored ^hello only matches at offset 0 (never at chunk boundary or after \n without (?m))
    let mut h = backing.read_handle();
    let r_anchor = stream_search_with_mode(
        &mut h,
        &path,
        "^hello",
        QueryMode::Text,
        0,
        SearchDirection::Forward,
        small_budget,
        &cancel,
        None,
    )
    .unwrap();
    assert_eq!(format_stream_match_offsets(&r_anchor), vec![(0, 5)]);

    // 2. Multiline (?m)^ matches exact line starts (offset 0 and byte after each non-final \n) without duplicates
    let mut h2 = backing.read_handle();
    let r_ml = stream_search_with_mode(
        &mut h2,
        &path,
        "(?m)^hello",
        QueryMode::Text,
        0,
        SearchDirection::Forward,
        small_budget,
        &cancel,
        None,
    )
    .unwrap();
    let second_hello = text.windows(11).position(|w| w == b"hello again").unwrap() as u64;
    assert_eq!(
        format_stream_match_offsets(&r_ml),
        vec![(0, 5), (second_hello, second_hello + 5)]
    );

    // 3. Multiline \s+ crossing newline foo\nbar
    let mut h3 = backing.read_handle();
    let r_ws = stream_search_with_mode(
        &mut h3,
        &path,
        r"foo\s+bar",
        QueryMode::Text,
        0,
        SearchDirection::Forward,
        small_budget,
        &cancel,
        None,
    )
    .unwrap();
    let foo_off = text.windows(7).position(|w| w == b"foo\nbar").unwrap() as u64;
    assert_eq!(
        format_stream_match_offsets(&r_ws),
        vec![(foo_off, foo_off + 7)]
    );

    // 4. QueryMode::Text treats "41 42" as literal ASCII, NOT raw bytes 0x41 0x42
    let mut h4 = backing.read_handle();
    let r_lit = stream_search_with_mode(
        &mut h4,
        &path,
        "41 42",
        QueryMode::Text,
        0,
        SearchDirection::Forward,
        small_budget,
        &cancel,
        None,
    )
    .unwrap();
    let lit_off = text.windows(5).position(|w| w == b"41 42").unwrap() as u64;
    assert_eq!(
        format_stream_match_offsets(&r_lit),
        vec![(lit_off, lit_off + 5)]
    );

    // 5. QueryMode::Hex crosses chunk boundaries cleanly and rejects malformed hex queries
    let mut h5 = backing.read_handle();
    let r_hex = stream_search_with_mode(
        &mut h5,
        &path,
        "0x00 0x01 de:ad:be:ef",
        QueryMode::Hex,
        0,
        SearchDirection::Forward,
        small_budget,
        &cancel,
        None,
    )
    .unwrap();
    let hex_off = text
        .windows(6)
        .position(|w| w == b"\x00\x01\xde\xad\xbe\xef")
        .unwrap() as u64;
    assert_eq!(
        format_stream_match_offsets(&r_hex),
        vec![(hex_off, hex_off + 6)]
    );
    assert!(ParsedSearchQuery::parse_with_mode("0x", QueryMode::Hex).is_err());
    assert!(ParsedSearchQuery::parse_with_mode("0x1 0x2", QueryMode::Hex).is_err());
    assert!(ParsedSearchQuery::parse_with_mode("A B", QueryMode::Hex).is_err());

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_hex_pattern_crossing_newline_and_overlap_no_double_match() {
    let mut data = b"XZZZY\x00\x0d\x0a\xde\xadW".to_vec();
    data.extend_from_slice(&[b'B'; 600]);
    let path = write_temp_file("hexing_stream_hex_nl.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let budget = SearchBudget {
        max_matches: 10,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: 3,
        overlap_bytes: 1,
        include_preview: true,
    };

    let mut h = backing.read_handle();
    let zz = stream_search(
        &mut h,
        &path,
        "ZZ",
        0,
        SearchDirection::Forward,
        budget,
        &cancel,
        None,
    )
    .unwrap();
    assert_eq!(format_stream_match_offsets(&zz), vec![(1, 3)]);

    let mut h2 = backing.read_handle();
    let hex_res = stream_search(
        &mut h2,
        &path,
        "0d 0a de ad",
        0,
        SearchDirection::Forward,
        SearchBudget::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert_eq!(format_stream_match_offsets(&hex_res), vec![(6, 10)]);

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_cancel_and_progress_and_mmap_mid_scan_truncation() {
    let mut data = vec![b'M'; 4096];
    data[512..518].copy_from_slice(b"SURVIV");
    data[3000..3006].copy_from_slice(b"SURVIV");
    let path = write_temp_file("hexing_stream_cancel.bin", &data);
    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::Mmap,
            ..Default::default()
        },
    )
    .unwrap();

    let cancel = Arc::new(AtomicBool::new(true));
    let mut h = backing.read_handle();
    let cancelled = stream_search(
        &mut h,
        &path,
        "M",
        128,
        SearchDirection::Forward,
        SearchBudget::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert_eq!(cancelled.stop_reason, SearchStopReason::Cancelled);
    assert!(!cancelled.done);
    assert_eq!(cancelled.next_offset, Some(128));

    let cancel_ok = Arc::new(AtomicBool::new(false));
    let mut h_trunc = backing.read_handle();
    let mut ticks = 0usize;
    let mut cb = |scanned: u64, total: u64| {
        ticks += 1;
        assert!(scanned <= total);
        if ticks == 1 {
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            let _ = f.set_len(2048);
        }
    };
    let res = stream_search(
        &mut h_trunc,
        &path,
        "SURVIV",
        0,
        SearchDirection::Forward,
        SearchBudget {
            max_matches: 10,
            max_scan_bytes: 0,
            timeout_ms: 0,
            chunk_bytes: 1024,
            overlap_bytes: 64,
            include_preview: true,
        },
        &cancel_ok,
        Some(&mut cb),
    )
    .unwrap();
    assert!(ticks >= 2);
    assert!(res.done);
    assert_eq!(res.stop_reason, SearchStopReason::Eof);
    // Verify mid-scan Mmap -> Pread downgrade actually occurred and truncated matches were excluded
    assert!(h_trunc.borrow_direct_slice().is_none());
    assert_eq!(h_trunc.file_size(), 2048);
    assert_eq!(format_stream_match_offsets(&res), vec![(512, 518)]);

    // Backward PagedPread truncation refreshes file_size and scans surviving [0..new_len)
    let bwd_path = write_temp_file("hexing_stream_bwd_trunc.bin", &data);
    let bwd_backing = FileBacking::open(
        &bwd_path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    // Truncate to 1500 before backward scan starting at stale 4096
    std::fs::OpenOptions::new()
        .write(true)
        .open(&bwd_path)
        .unwrap()
        .set_len(1500)
        .unwrap();
    let mut h_bwd = bwd_backing.read_handle();
    let bwd_res = stream_search(
        &mut h_bwd,
        &bwd_path,
        "SURVIV",
        4096,
        SearchDirection::Backward,
        SearchBudget {
            max_matches: 10,
            max_scan_bytes: 0,
            timeout_ms: 0,
            chunk_bytes: 512,
            overlap_bytes: 32,
            include_preview: false,
        },
        &cancel_ok,
        None,
    )
    .unwrap();
    assert!(bwd_res.done);
    assert_eq!(bwd_res.stop_reason, SearchStopReason::Bof);
    assert_eq!(format_stream_match_offsets(&bwd_res), vec![(512, 518)]);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&bwd_path);
}

#[test]
fn test_slot_manager_transactional_eviction_and_reopen_focus_preserves_state() {
    use hexing_unit::config::ViewMode;
    let dir = std::env::temp_dir().join("hexing_slot_tx_evict_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let f1 = dir.join("f1.bin");
    let f2 = dir.join("f2.bin");
    let f3 = dir.join("f3.bin");
    std::fs::write(&f1, vec![b'A'; 4096]).unwrap();
    std::fs::write(&f2, vec![b'B'; 2048]).unwrap();
    std::fs::write(&f3, vec![b'C'; 4096]).unwrap();

    let mut engine = hexing_unit::engine::FileEngine::new(dir.clone(), 8192);
    engine.set_backing_config(BackingConfig {
        mode: BackingMode::Auto,
        max_memory_bytes: Some(5000),
        ..Default::default()
    });
    // Open f1 as Focus (HeapSnapshot = 4096 bytes)
    let r1 = engine
        .open_slot_with_options(&f1, None, Some(BackingMode::Snapshot), None, true)
        .unwrap();
    assert_eq!(r1.backing, BackingKind::HeapSnapshot);
    engine.set_view_mode(ViewMode::PlainText);
    engine.search_sync("AAA".to_string(), 0, 5, 1024).unwrap();
    assert!(!engine.grep_state.matches.is_empty());

    // Open f2 as Ambient PagedPread
    let r2 = engine
        .open_slot_with_options(&f2, None, Some(BackingMode::PagedPread), None, false)
        .unwrap();
    assert_eq!(engine.slots.len(), 2);

    // 1. Doomed Snapshot open exceeding budget must fail WITHOUT evicting healthy f2 Ambient slot
    let doomed = engine.open_slot_with_options(&f3, None, Some(BackingMode::Snapshot), None, false);
    assert!(doomed.is_err());
    assert_eq!(engine.slots.len(), 2);
    assert!(engine.slots.resolve_target(Some(r2.slot_id)).is_ok());

    // 2. Auto open of f3 when Focus holds 4096/5000 bytes demotes f3 to Mmap/PagedPread cleanly
    let r3 = engine
        .open_slot_with_options(&f3, None, Some(BackingMode::Auto), None, false)
        .unwrap();
    assert_ne!(r3.backing, BackingKind::HeapSnapshot);

    // 3. Reopening already-focused f1 with focus=false preserves Focus PlainText view & grep_state
    let reopen = engine
        .open_slot_with_options(&f1, None, None, None, false)
        .unwrap();
    assert!(reopen.reused);
    assert!(reopen.focused);
    assert_eq!(engine.view_mode, ViewMode::PlainText);
    assert!(!engine.grep_state.matches.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_engine_search_sync_finds_matches_and_updates_grep_state() {
    let content = b"alpha needle beta needle gamma";
    let path = write_temp_file("hexing_engine_search_sync.txt", content);
    let mut engine = hexing_unit::engine::FileEngine::new(std::env::temp_dir(), 1024);
    engine.open_file(&path).unwrap();

    let res = engine.search_sync("needle".to_string(), 0, 10, 1024).unwrap();
    assert_eq!(res.matches.len(), 2);
    assert_eq!(res.matches[0].start, 6);
    assert_eq!(res.matches[0].end, 12);
    assert_eq!(res.matches[1].start, 18);
    assert_eq!(engine.grep_state.matches.len(), 2);
    assert!(!engine.grep_state.is_searching);
    assert_eq!(engine.status(), &hexing_unit::engine::EngineStatus::Ready);

    let _ = std::fs::remove_file(path);
}

#[test]
fn test_engine_multi_slot_focus_switch_and_ambient_isolation() {
    use hexing_unit::config::{ViewMode, TRANSFORMER_ID_HEX_SYMBOL};
    let dir = std::env::temp_dir().join("hexing_engine_multislot_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file_a = dir.join("a.txt");
    let file_b = dir.join("b.txt");
    std::fs::write(&file_a, b"AAAA_ALPHA_AAAA_ALPHA").unwrap();
    std::fs::write(&file_b, b"BBBB_BETA_BBBB_BETA_XYZ").unwrap();

    let mut engine = hexing_unit::engine::FileEngine::new(dir.clone(), 64 * 1024);
    let s1 = engine
        .open_slot_with_options(&file_a, Some(5), None, None, true)
        .unwrap();
    engine.set_view_mode(ViewMode::PlainText);

    let s2 = engine
        .open_slot_with_options(&file_b, Some(10), None, None, false)
        .unwrap();
    assert_eq!(engine.slots.focus_id(), Some(s1.slot_id));
    assert_eq!(engine.cursor_offset, 5);
    assert_eq!(engine.view_mode, ViewMode::PlainText);

    let (nav_cur, _, _) = engine
        .navigate_slot_offset(Some(s2.slot_id), 15, 16, 4)
        .unwrap();
    assert_eq!(nav_cur, 15);
    assert_eq!(engine.cursor_offset, 5);
    assert_eq!(engine.view_mode, ViewMode::PlainText);

    let (amb_view, amb_body, _) = engine
        .render_slot_agent_view(Some(s2.slot_id), 16, 4)
        .unwrap();
    assert_eq!(amb_view, TRANSFORMER_ID_HEX_SYMBOL);
    assert!(amb_body.contains("BETA"));
    assert_eq!(engine.view_mode, ViewMode::PlainText);

    engine.focus_slot(s2.slot_id).unwrap();
    assert_eq!(engine.cursor_offset, 15);
    assert_eq!(engine.view_mode, ViewMode::Hex);

    engine.focus_slot(s1.slot_id).unwrap();
    assert_eq!(engine.cursor_offset, 5);
    assert_eq!(engine.view_mode, ViewMode::PlainText);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_search_and_cancel() {
    let root = std::env::temp_dir();
    let content = b"hello world\nhello rust\nhello hexing\n";
    let path = write_temp_file("engine_test_search.txt", content);

    let mut engine = hexing_unit::engine::FileEngine::new(root, 1024);
    engine.open_file(&path).unwrap();

    engine
        .start_search("hello".to_string(), 0, 10, 1024 * 1024)
        .unwrap();
    assert!(engine.grep_state.is_searching);

    if let Some(handle) = engine.grep_thread.take() {
        let _ = handle.join();
    }
    let received = engine.poll_search_results();
    assert!(received);
    assert_eq!(engine.grep_state.matches.len(), 3);

    engine.cancel_and_join_search();
    assert!(!engine.grep_state.is_searching);

    let _ = std::fs::remove_file(path);
}

#[test]
fn test_engine_status_default_and_transitions() {
    let root = std::env::temp_dir();
    let mut engine = hexing_unit::engine::FileEngine::new(root, 1024);

    assert_eq!(
        hexing_unit::engine::EngineStatus::default(),
        hexing_unit::engine::EngineStatus::Ready
    );
    assert_eq!(engine.status(), &hexing_unit::engine::EngineStatus::Ready);

    engine.set_status(hexing_unit::engine::EngineStatus::Loading { target_offset: 100 });
    assert_eq!(
        engine.status(),
        &hexing_unit::engine::EngineStatus::Loading { target_offset: 100 }
    );

    engine.set_status(hexing_unit::engine::EngineStatus::Searching {
        query: "foo".to_string(),
    });
    assert_eq!(
        engine.status(),
        &hexing_unit::engine::EngineStatus::Searching {
            query: "foo".to_string()
        }
    );

    engine.set_status(hexing_unit::engine::EngineStatus::ErrorBanner(
        "test error".to_string(),
    ));
    assert_eq!(
        engine.status(),
        &hexing_unit::engine::EngineStatus::ErrorBanner("test error".to_string())
    );

    engine.set_status(hexing_unit::engine::EngineStatus::Ready);
    assert_eq!(engine.status(), &hexing_unit::engine::EngineStatus::Ready);
}

#[test]
fn test_workspace_boundary_allows_inside_and_denies_outside_or_traversal() {
    let base = std::env::temp_dir().join("hexing_ws_boundary_test");
    let inside_dir = base.join("ws");
    let outside_dir = base.join("outside");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&inside_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let inside_file = inside_dir.join("in.bin");
    let outside_file = outside_dir.join("out.bin");
    std::fs::write(&inside_file, b"inside").unwrap();
    std::fs::write(&outside_file, b"outside").unwrap();

    let mut engine = hexing_unit::engine::FileEngine::new(inside_dir.clone(), 1024);
    assert!(engine.open_file(&inside_file).is_ok());
    assert!(engine.open_file(std::path::Path::new("in.bin")).is_ok());

    assert!(engine.open_file(&outside_file).is_err());
    assert!(engine.open_file(std::path::Path::new("../outside/out.bin")).is_err());

    engine.set_workspace_boundary_enforcement(false);
    assert!(engine.open_file(&outside_file).is_ok());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_close_slot_promotes_mru_and_cycle_focus_wraps() {
    let dir = std::env::temp_dir().join("hexing_slots_cycle_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("1.bin");
    let f2 = dir.join("2.bin");
    let f3 = dir.join("3.bin");
    std::fs::write(&f1, b"one").unwrap();
    std::fs::write(&f2, b"two").unwrap();
    std::fs::write(&f3, b"three").unwrap();

    let mut mgr = hexing_unit::slots::SlotManager::new(8, 1024 * 1024);
    let cfg = hexing_unit::backing::BackingConfig::default();
    let s1 = mgr.open_slot(std::fs::canonicalize(&f1).unwrap(), None, &cfg, true).unwrap().slot_id;
    let s2 = mgr.open_slot(std::fs::canonicalize(&f2).unwrap(), None, &cfg, false).unwrap().slot_id;
    let s3 = mgr.open_slot(std::fs::canonicalize(&f3).unwrap(), None, &cfg, false).unwrap().slot_id;

    assert_eq!(mgr.cycle_focus(true), Some(s2));
    assert_eq!(mgr.cycle_focus(true), Some(s3));
    assert_eq!(mgr.cycle_focus(true), Some(s1));
    assert_eq!(mgr.cycle_focus(false), Some(s3));

    let promoted = mgr.close_slot(s3).unwrap();
    assert_eq!(promoted, Some(s1));
    assert_eq!(mgr.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_opening_paged_pread_does_not_evict_warm_ambient_snapshots() {
    let dir = std::env::temp_dir().join("hexing_slots_pread_no_evict");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("s1.bin");
    let f2 = dir.join("s2.bin");
    let big = dir.join("big.bin");
    std::fs::write(&f1, vec![1u8; 400]).unwrap();
    std::fs::write(&f2, vec![2u8; 400]).unwrap();
    std::fs::write(&big, vec![3u8; 2000]).unwrap();

    let mut mgr = hexing_unit::slots::SlotManager::new(8, 900);
    let snap_cfg = hexing_unit::backing::BackingConfig {
        mode: hexing_unit::backing::BackingMode::Snapshot,
        ..Default::default()
    };
    let pread_cfg = hexing_unit::backing::BackingConfig {
        mode: hexing_unit::backing::BackingMode::PagedPread,
        ..Default::default()
    };

    let r1 = mgr.open_slot(std::fs::canonicalize(&f1).unwrap(), None, &snap_cfg, true).unwrap();
    let r2 = mgr.open_slot(std::fs::canonicalize(&f2).unwrap(), None, &snap_cfg, false).unwrap();
    assert_eq!(mgr.total_ram_bytes(), 800);

    let r3 = mgr.open_slot(std::fs::canonicalize(&big).unwrap(), None, &pread_cfg, false).unwrap();
    assert!(r3.evicted_slots.is_empty());
    assert_eq!(r3.backing, hexing_unit::backing::BackingKind::PagedPread);
    assert!(mgr.resolve_target(Some(r1.slot_id)).is_ok());
    assert!(mgr.resolve_target(Some(r2.slot_id)).is_ok());
    assert_eq!(mgr.total_ram_bytes(), 800);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_engine_jump_and_eof_clamping_boundaries() {
    use hexing_unit::engine::{EngineSignal, FileEngine};

    let root = std::env::temp_dir();
    let p_in = root.join("engine_moved_jump_in_bounds.bin");
    let p_small = root.join("engine_moved_small_jump.bin");
    let p_gg = root.join("engine_moved_gg_unaligned.bin");
    let p_eof = root.join("engine_moved_eof_clamping.bin");
    std::fs::write(&p_in, vec![b'B'; 200]).unwrap();
    std::fs::write(&p_small, vec![b'C'; 10]).unwrap();
    std::fs::write(&p_gg, vec![b'D'; 200]).unwrap();
    std::fs::write(&p_eof, vec![b'E'; 100]).unwrap();

    let mut engine = FileEngine::new(root.clone(), 1024);
    engine.open_file(&p_in).unwrap();
    engine.handle_signal(EngineSignal::JumpToOffset(20), 16, 4).unwrap();
    assert_eq!(engine.active_view().unwrap().viewport_start_offset(), 0);
    assert_eq!(engine.cursor_offset, 20);

    let mut engine = FileEngine::new(root.clone(), 1024);
    engine.open_file(&p_small).unwrap();
    engine.handle_signal(EngineSignal::JumpToOffset(u64::MAX), 16, 4).unwrap();
    assert_eq!(engine.active_view().unwrap().viewport_start_offset(), 0);
    assert_eq!(engine.cursor_offset, 9);

    let mut engine = FileEngine::new(root.clone(), 1024);
    engine.open_file_at_offset(&p_gg, 10).unwrap();
    assert_eq!(engine.active_view().unwrap().viewport_start_offset(), 10);
    engine.handle_signal(EngineSignal::JumpToOffset(0), 16, 4).unwrap();
    assert_eq!(engine.active_view().unwrap().viewport_start_offset(), 0);
    assert_eq!(engine.cursor_offset, 0);

    let mut engine = FileEngine::new(root.clone(), 1024);
    engine.open_file(&p_eof).unwrap();
    engine.handle_signal(EngineSignal::JumpToOffset(99), 16, 4).unwrap();
    engine
        .handle_signal(EngineSignal::RequestSlide { row_delta: 1, byte_delta: 1 }, 16, 4)
        .unwrap();
    assert_eq!(engine.cursor_offset, 99);

    let exabyte_offset: u64 = 10_000_000_000_000_000_000;
    engine.cursor_offset = exabyte_offset.saturating_add(100);
    assert_eq!(engine.cursor_offset, exabyte_offset + 100);
    engine.cursor_offset = 10u64.saturating_sub(100);
    assert_eq!(engine.cursor_offset, 0);

    for p in [p_in, p_small, p_gg, p_eof] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn test_pin_region_serves_private_ram_and_detects_staleness() {
    use hexing_unit::backing::{BackingConfig, BackingKind, BackingMode};
    use hexing_unit::slots::{PinId, SlotManager};
    use std::io::Write;

    let dir = std::env::temp_dir().join("hexing_slots_pin_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("data.bin");
    std::fs::write(&f1, b"HEADER_0123456789_PAYLOAD_ABCDEFGH").unwrap();
    let f1_canon = std::fs::canonicalize(&f1).unwrap();

    let mut mgr = SlotManager::new(8, 64 * 1024);
    let pread_cfg = BackingConfig {
        mode: BackingMode::PagedPread,
        ..Default::default()
    };
    let opened = mgr.open_slot(f1_canon.clone(), Some(0), &pread_cfg, true).unwrap();
    assert_eq!(opened.backing, BackingKind::PagedPread);

    let pin = mgr
        .pin_region(Some(opened.slot_id), 7, 10, Some("digits".into()))
        .unwrap();
    assert_eq!(pin.id, PinId(1));
    assert_eq!(pin.len, 10);
    assert!(!pin.stale);

    let slot = mgr.resolve_target_mut(Some(opened.slot_id)).unwrap();
    assert_eq!(slot.pinned_bytes(), 10);
    assert_eq!(slot.find_pinned_slice(7, 10), Some(&b"0123456789"[..]));
    slot.sync_viewport_to(7, 10, 1).unwrap();
    assert_eq!(slot.active_viewport_bytes(), b"0123456789");

    {
        let mut f = std::fs::OpenOptions::new().write(true).open(&f1_canon).unwrap();
        f.write_all(b"MUTATED_BY_EXTERNAL_WRITER_99999999999").unwrap();
    }
    let _ = slot.check_freshness().unwrap();
    let summary = slot.summary(true);
    assert!(summary.stale);
    assert!(summary.pins[0].stale);
    assert_eq!(slot.find_pinned_slice(7, 10), Some(&b"0123456789"[..]));

    assert_eq!(mgr.unpin_region(Some(opened.slot_id), Some(pin.id)).unwrap(), 1);
    assert_eq!(mgr.resolve_target(Some(opened.slot_id)).unwrap().pinned_bytes(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}
