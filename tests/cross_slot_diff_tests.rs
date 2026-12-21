//! Comprehensive Track 3 invariant tests:
//! - Range-clamped forward & backward streaming search
//! - Cross-slot resumable search slicing equivalence & progress monotonicity
//! - Derived slots (Lego Stud 4) RAM budgeting, freshness, search & diff composability
//! - Streaming binary diff (`stream_diff_handles` & `FileEngine::compare_slots` / `jump_diff`)

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hexing_unit::backing::{BackingConfig, BackingKind, BackingMode, ByteRange, FileBacking};
use hexing_unit::cross_slot::SearchScope;
use hexing_unit::diff_stream::{
    encode_hex_lower, stream_diff_handles, DiffBudget, DiffRun, DiffStopReason,
};
use hexing_unit::engine::FileEngine;
use hexing_unit::search::QueryMode;
use hexing_unit::search_stream::{
    stream_search_range, SearchBudget, SearchDirection, SearchStopReason,
};
use hexing_unit::slots::{SlotId, SlotOrigin};

fn make_temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hexing_t3_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn open_handle(path: &Path, mode: BackingMode) -> hexing_unit::backing::BackingReadHandle {
    let cfg = BackingConfig {
        mode,
        ..Default::default()
    };
    FileBacking::open(path, &cfg).unwrap().read_handle()
}

#[allow(clippy::too_many_arguments)]
fn collect_all_range_matches(
    path: &Path,
    mode: BackingMode,
    query: &str,
    start: u64,
    bound: Option<u64>,
    dir: SearchDirection,
    chunk_bytes: usize,
    max_scan_bytes: u64,
    max_matches: usize,
) -> Vec<(u64, u64)> {
    let mut handle = open_handle(path, mode);
    let cancel = AtomicBool::new(false);
    let mut cur = start;
    let mut out = Vec::new();
    for _ in 0..500 {
        let res = stream_search_range(
            &mut handle,
            path,
            query,
            QueryMode::Text,
            cur,
            bound,
            dir,
            SearchBudget {
                max_matches,
                max_scan_bytes,
                timeout_ms: 0,
                chunk_bytes,
                overlap_bytes: 32,
                include_preview: false,
            },
            &cancel,
            None,
        )
        .unwrap();
        for m in &res.matches {
            out.push((m.start, m.end));
        }
        if res.done {
            break;
        }
        let next = res.next_offset.expect("next_offset required when !done");
        assert_ne!(next, cur, "pagination cursor must make progress");
        cur = next;
    }
    out.sort_unstable();
    out
}

#[test]
fn test_range_clamped_search_forward_and_backward_equivalence_all_backings() {
    let dir = make_temp_dir("range_clamp");
    // Place NEEDLE at offsets 10, 50, 95 (straddles 100!), 120, 180, 240
    let mut data = vec![b'.'; 300];
    for &off in &[10usize, 50, 95, 120, 180, 240] {
        data[off..off + 6].copy_from_slice(b"NEEDLE");
    }
    let path = write_file(&dir, "hay.bin", &data);

    // Range [40, 100): must find ONLY offset 50 (offset 10 < 40; offset 95..101 exceeds 100!)
    for mode in [BackingMode::Snapshot, BackingMode::Mmap, BackingMode::PagedPread] {
        let fwd_one = collect_all_range_matches(
            &path,
            mode,
            "NEEDLE",
            40,
            Some(100),
            SearchDirection::Forward,
            64,
            0,
            50,
        );
        let fwd_sliced = collect_all_range_matches(
            &path,
            mode,
            "NEEDLE",
            40,
            Some(100),
            SearchDirection::Forward,
            17,
            23,
            1,
        );
        assert_eq!(fwd_one, vec![(50, 56)], "mode={:?}", mode);
        assert_eq!(fwd_sliced, fwd_one, "mode={:?}", mode);

        // Full range [40, 200): must find 50, 95, 120, 180
        let fwd_mid = collect_all_range_matches(
            &path,
            mode,
            "NEEDLE",
            40,
            Some(200),
            SearchDirection::Forward,
            19,
            29,
            1,
        );
        assert_eq!(
            fwd_mid,
            vec![(50, 56), (95, 101), (120, 126), (180, 186)],
            "mode={:?}",
            mode
        );

        // Backward from 200 down to bound 40: must find 50, 95, 120, 180 (NOT 10, NOT 240)
        let bwd_one = collect_all_range_matches(
            &path,
            mode,
            "NEEDLE",
            200,
            Some(40),
            SearchDirection::Backward,
            64,
            0,
            50,
        );
        let bwd_sliced = collect_all_range_matches(
            &path,
            mode,
            "NEEDLE",
            200,
            Some(40),
            SearchDirection::Backward,
            17,
            23,
            1,
        );
        assert_eq!(bwd_one, fwd_mid, "bwd one-shot mode={:?}", mode);
        assert_eq!(bwd_sliced, fwd_mid, "bwd sliced mode={:?}", mode);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cross_slot_search_slicing_equivalence_and_focus_invariance() {
    let dir = make_temp_dir("cross_slot_equiv");
    let mut b1 = vec![b'x'; 200];
    b1[10..15].copy_from_slice(b"TOKEN");
    b1[195..200].copy_from_slice(b"TOKEN"); // exact EOF match!
    let f1 = write_file(&dir, "f1.bin", &b1);
    let f2 = write_file(&dir, "f2_empty.bin", &[]); // 0-byte slot!
    let mut b3 = vec![b'y'; 250];
    b3[0..5].copy_from_slice(b"TOKEN");
    b3[120..125].copy_from_slice(b"TOKEN");
    b3[245..250].copy_from_slice(b"TOKEN");
    let f3 = write_file(&dir, "f3.bin", &b3);

    let mut engine = FileEngine::new(dir.clone(), 4096);
    let s1 = engine
        .open_slot_with_options(&f1, None, Some(BackingMode::Snapshot), None, true)
        .unwrap()
        .slot_id;
    let s2 = engine
        .open_slot_with_options(&f2, None, Some(BackingMode::PagedPread), None, false)
        .unwrap()
        .slot_id;
    let s3 = engine
        .open_slot_with_options(&f3, None, Some(BackingMode::PagedPread), None, false)
        .unwrap()
        .slot_id;

    // Seed focus slot grep_state so we verify non-focus explicit search never clobbers it
    engine.grep_state.query = "KEEP_ME".to_string();
    let cancel = Arc::new(AtomicBool::new(false));

    // One-shot full scan across AllSlots
    let mut progress_log = Vec::new();
    let mut cb = |p: u64, t: u64| progress_log.push((p, t));
    let full = engine
        .stream_search_slots(
            SearchScope::AllSlots,
            "TOKEN",
            QueryMode::Text,
            None,
            None,
            SearchDirection::Forward,
            SearchBudget {
                max_matches: 50,
                max_scan_bytes: 0,
                timeout_ms: 0,
                chunk_bytes: 64,
                overlap_bytes: 16,
                include_preview: false,
            },
            &cancel,
            Some(&mut cb),
        )
        .unwrap();
    assert!(full.done);
    assert_eq!(full.stop_reason, SearchStopReason::Eof);
    assert_eq!(full.slots_completed, vec![s1, s2, s3]);
    assert!(full.slots_remaining.is_empty());
    let expected: Vec<(SlotId, u64, u64)> = full
        .matches
        .iter()
        .map(|m| (m.slot_id, m.matched.start, m.matched.end))
        .collect();
    assert_eq!(
        expected,
        vec![
            (s1, 10, 15),
            (s1, 195, 200),
            (s3, 0, 5),
            (s3, 120, 125),
            (s3, 245, 250),
        ]
    );
    // Cumulative progress must be monotonically non-decreasing
    for w in progress_log.windows(2) {
        assert!(w[1].0 >= w[0].0, "progress regressed: {:?}", progress_log);
    }

    // Now paginate with tiny budget (max_matches=1, max_scan_bytes=37) AND mutate focus between slices!
    let mut sliced = Vec::new();
    let mut resume_slot = None;
    let mut resume_off = None;
    let mut flip = false;
    for step in 0..100 {
        let res = engine
            .stream_search_slots(
                SearchScope::AllSlots,
                "TOKEN",
                QueryMode::Text,
                resume_slot,
                resume_off,
                SearchDirection::Forward,
                SearchBudget {
                    max_matches: 1,
                    max_scan_bytes: 37,
                    timeout_ms: 0,
                    chunk_bytes: 23,
                    overlap_bytes: 16,
                    include_preview: false,
                },
                &cancel,
                None,
            )
            .unwrap();
        for m in &res.matches {
            sliced.push((m.slot_id, m.matched.start, m.matched.end));
        }
        // Mutate focus between pagination calls to prove stable ascending SlotId order
        flip = !flip;
        let _ = engine.focus_slot(if flip { s3 } else { s1 });
        if res.done {
            assert_eq!(res.slots_completed, vec![s1, s2, s3]);
            break;
        }
        let next_s = res.next_slot_id.expect("next_slot_id required");
        let next_o = res.next_offset.expect("next_offset required");
        assert!(
            (Some(next_s), Some(next_o)) != (resume_slot, resume_off) || step == 0,
            "cursor stalled at {:?}:{:?}",
            next_s,
            next_o
        );
        resume_slot = Some(next_s);
        resume_off = Some(next_o);
    }
    assert_eq!(sliced, expected);

    // Explicit search on s3 only must not clobber focus slot s1's grep_state
    engine.focus_slot(s1).unwrap();
    engine.grep_state.query = "UNTOUCHED".to_string();
    let res_s3 = engine
        .stream_search_slots(
            SearchScope::ExplicitSlots(vec![s3]),
            "TOKEN",
            QueryMode::Text,
            None,
            None,
            SearchDirection::Backward,
            SearchBudget::default(),
            &cancel,
            None,
        )
        .unwrap();
    assert!(res_s3.done);
    assert_eq!(res_s3.matches.len(), 3);
    assert_eq!(engine.grep_state.query, "UNTOUCHED");

    // Invalid resume_slot_id not in target list must error
    let err = engine.stream_search_slots(
        SearchScope::ExplicitSlots(vec![s1, s2]),
        "TOKEN",
        QueryMode::Text,
        Some(s3),
        Some(0),
        SearchDirection::Forward,
        SearchBudget::default(),
        &cancel,
        None,
    );
    assert!(err.is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_derived_slot_budget_eviction_freshness_search_and_diff() {
    let dir = make_temp_dir("derived_slot");
    let f1 = write_file(&dir, "orig.bin", &vec![0xAA; 500]);
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.set_backing_config(BackingConfig {
        mode: BackingMode::Snapshot,
        max_memory_bytes: Some(1200),
        ..Default::default()
    });

    let s1 = engine
        .open_slot_with_options(&f1, None, Some(BackingMode::Snapshot), None, true)
        .unwrap()
        .slot_id;
    assert_eq!(engine.slots.total_ram_bytes(), 500);

    // Open a 400-byte derived ambient slot (total 900 <= 1200)
    let mut derived_bytes = vec![0xAA; 400];
    derived_bytes[100..104].copy_from_slice(b"DIFF");
    let d1 = engine
        .open_derived_slot(
            "zlib payload!",
            Arc::new(derived_bytes),
            SlotOrigin {
                source_slot: Some(s1),
                source_range: Some(ByteRange::bounded(0, 500)),
                producer: "plugin.zlib".to_string(),
            },
            false,
        )
        .unwrap();
    assert!(d1.is_derived);
    assert!(!d1.focused);
    assert_eq!(d1.backing, BackingKind::HeapSnapshot);
    assert_eq!(engine.slots.total_ram_bytes(), 900);

    let meta = engine
        .slots
        .resolve_target(Some(d1.slot_id))
        .unwrap()
        .summary(false);
    assert!(meta.is_derived);
    assert!(meta.path.to_string_lossy().starts_with("derived://"));
    assert_eq!(
        meta.origin.as_ref().map(|o| o.producer.as_str()),
        Some("plugin.zlib")
    );

    // Freshness check on derived slot must never mark stale
    let slot_mut = engine.slots.resolve_target_mut(Some(d1.slot_id)).unwrap();
    assert_eq!(
        slot_mut.check_freshness().unwrap(),
        hexing_unit::backing::FreshnessStatus::Fresh
    );
    assert!(!slot_mut.stale);

    // Search + diff work transparently on derived slots!
    let cancel = Arc::new(AtomicBool::new(false));
    let search_res = engine
        .stream_search_slot(
            Some(d1.slot_id),
            "DIFF",
            QueryMode::Text,
            0,
            SearchDirection::Forward,
            SearchBudget::default(),
            &cancel,
            None,
        )
        .unwrap();
    assert_eq!(search_res.matches.len(), 1);
    assert_eq!(search_res.matches[0].start, 100);

    let diff_res = engine
        .compare_slots(
            s1,
            0,
            None,
            d1.slot_id,
            0,
            None,
            DiffBudget::default(),
            &cancel,
            None,
        )
        .unwrap();
    assert!(diff_res.done);
    assert!(!diff_res.equal);
    assert_eq!(diff_res.tail_a_bytes, 100);
    assert_eq!(diff_res.tail_b_bytes, 0);
    assert_eq!(diff_res.diffs.len(), 1);
    assert_eq!(diff_res.diffs[0].offset_a, 100);
    assert_eq!(diff_res.diffs[0].len, 4);
    assert_eq!(encode_hex_lower(&diff_res.diffs[0].preview_b), "44494646");

    // Opening another 500-byte derived ambient slot evicts d1 (400B) to fit 500 + 500 <= 1200
    let d2 = engine
        .open_derived_slot(
            "second",
            Arc::new(vec![0xBB; 500]),
            SlotOrigin {
                source_slot: None,
                source_range: None,
                producer: "test".to_string(),
            },
            false,
        )
        .unwrap();
    assert_eq!(d2.evicted_slots, vec![d1.slot_id]);
    assert!(engine.slots.resolve_target(Some(d1.slot_id)).is_err());
    // compare_state referenced evicted d1 -> must be invalidated!
    assert!(engine.compare_state.is_none());

    // Oversized derived slot exceeding protected focus RAM + budget must fail cleanly
    let too_big = engine.open_derived_slot(
        "huge",
        Arc::new(vec![0u8; 900]),
        SlotOrigin {
            source_slot: None,
            source_range: None,
            producer: "test".to_string(),
        },
        false,
    );
    assert!(too_big.is_err());
    // Focus slot must still be intact
    assert_eq!(engine.slots.focus_id(), Some(s1));

    let _ = std::fs::remove_dir_all(&dir);
}

fn coalesce_diff_runs(runs: Vec<DiffRun>) -> Vec<(u64, u64, u64)> {
    let mut merged: Vec<(u64, u64, u64)> = Vec::new();
    for r in runs {
        if let Some(last) = merged.last_mut()
            && last.0 + last.2 == r.offset_a
            && last.1 + last.2 == r.offset_b
        {
            last.2 += r.len;
            continue;
        }
        merged.push((r.offset_a, r.offset_b, r.len));
    }
    merged
}

#[test]
fn test_stream_diff_handles_slicing_coalescing_simd_skip_and_all_backing_combos() {
    let dir = make_temp_dir("diff_combos");
    // 10 KiB payload with multiple runs including one spanning chunk boundaries and >4KiB equal gap
    let mut a = vec![0x11u8; 10_000];
    let mut b = a.clone();
    // Run 1: bytes 10..20 (10 bytes)
    b[10..20].fill(0x22);
    // Run 2: bytes 4000..4200 (200 bytes — spans 4096 boundary, followed by >4096 identical SIMD block)
    for (i, byte) in b.iter_mut().enumerate().take(4200).skip(4000) {
        *byte = 0x80 | ((i & 0x7F) as u8);
    }
    // Run 3: bytes 9500..9510 (10 bytes)
    b[9500..9510].fill(0xFF);
    // Add 37 trailing bytes to A so tail_a_bytes == 37
    a.extend_from_slice(&[0x99u8; 37]);

    let fa = write_file(&dir, "a.bin", &a);
    let fb = write_file(&dir, "b.bin", &b);

    let combos = [
        (BackingMode::Snapshot, BackingMode::Snapshot),
        (BackingMode::Mmap, BackingMode::Mmap),
        (BackingMode::PagedPread, BackingMode::PagedPread),
        (BackingMode::Mmap, BackingMode::PagedPread),
        (BackingMode::Snapshot, BackingMode::PagedPread),
    ];

    let cancel = AtomicBool::new(false);
    for (mode_a, mode_b) in combos {
        let mut ha = open_handle(&fa, mode_a);
        let mut hb = open_handle(&fb, mode_b);

        // One-shot full diff
        let full = stream_diff_handles(
            &mut ha,
            0,
            None,
            &mut hb,
            0,
            None,
            DiffBudget {
                max_diffs: 50,
                max_scan_bytes: 0,
                timeout_ms: 0,
                chunk_bytes: 1024,
                preview_bytes: 16,
            },
            &cancel,
            None,
        )
        .unwrap();
        assert!(full.done);
        assert!(!full.equal);
        assert!(!full.open_run_split);
        assert_eq!(full.stop_reason, DiffStopReason::Eof);
        assert_eq!(full.tail_a_bytes, 37);
        assert_eq!(full.tail_b_bytes, 0);
        let expected: Vec<(u64, u64, u64)> = full
            .diffs
            .iter()
            .map(|r| (r.offset_a, r.offset_b, r.len))
            .collect();
        assert_eq!(
            expected,
            vec![(10, 10, 10), (4000, 4000, 200), (9500, 9500, 10)],
            "combo=({:?},{:?})",
            mode_a,
            mode_b
        );
        assert_eq!(full.diffs[1].preview_a.len(), 16);
        assert_eq!(full.diffs[1].preview_b.len(), 16);

        // Sliced diff with tiny max_diffs=1 and max_scan_bytes=512 (triggers BOTH DiffLimit & Budget mid-run split!)
        let mut off_a = 0u64;
        let mut off_b = 0u64;
        let mut collected = Vec::new();
        let mut saw_split = false;
        let mut saw_diff_limit = false;
        for _ in 0..200 {
            let res = stream_diff_handles(
                &mut ha,
                off_a,
                None,
                &mut hb,
                off_b,
                None,
                DiffBudget {
                    max_diffs: 1,
                    max_scan_bytes: 512,
                    timeout_ms: 0,
                    chunk_bytes: 256,
                    preview_bytes: 8,
                },
                &cancel,
                None,
            )
            .unwrap();
            if res.stop_reason == DiffStopReason::DiffLimit {
                saw_diff_limit = true;
                assert!(!res.open_run_split);
            }
            if res.open_run_split {
                saw_split = true;
                assert_eq!(res.stop_reason, DiffStopReason::Budget);
            }
            collected.extend(res.diffs);
            if res.done {
                assert_eq!(res.tail_a_bytes, 37);
                break;
            }
            let na = res.next_offset_a.unwrap();
            let nb = res.next_offset_b.unwrap();
            assert!(na > off_a && nb > off_b);
            off_a = na;
            off_b = nb;
        }
        assert!(saw_diff_limit, "expected DiffLimit stop");
        assert!(saw_split, "expected mid-run Budget open_run_split");
        assert_eq!(coalesce_diff_runs(collected), expected);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_stream_diff_same_slot_equal_and_overlapping_and_offset_past_eof() {
    let dir = make_temp_dir("diff_same_slot");
    let mut data = vec![0x33u8; 5000];
    data[100] = 0x44;
    let f = write_file(&dir, "same.bin", &data);
    let mut ha = open_handle(&f, BackingMode::Mmap);
    let mut hb = ha.clone();
    let cancel = AtomicBool::new(false);

    // O(1) self-equality short-circuit (same file, same offset)
    let eq = stream_diff_handles(
        &mut ha,
        0,
        None,
        &mut hb,
        0,
        None,
        DiffBudget::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(eq.done && eq.equal);
    assert_eq!(eq.bytes_compared, 5000);
    assert!(eq.diffs.is_empty());

    // Overlapping offsets in the same file (0 vs 50)
    let ov = stream_diff_handles(
        &mut ha,
        0,
        Some(300),
        &mut hb,
        50,
        Some(300),
        DiffBudget {
            chunk_bytes: 128,
            ..Default::default()
        },
        &cancel,
        None,
    )
    .unwrap();
    assert!(ov.done && !ov.equal);
    // Diff at pos=50 (a[50]=0x33 vs b[100]=0x44) and pos=100 (a[100]=0x44 vs b[150]=0x33)
    assert_eq!(ov.diffs.len(), 2);
    assert_eq!((ov.diffs[0].offset_a, ov.diffs[0].offset_b, ov.diffs[0].len), (50, 100, 1));
    assert_eq!((ov.diffs[1].offset_a, ov.diffs[1].offset_b, ov.diffs[1].len), (100, 150, 1));

    // Offset past EOF -> 0 bytes compared, equal=true
    let past = stream_diff_handles(
        &mut ha,
        99_999,
        None,
        &mut hb,
        99_999,
        None,
        DiffBudget::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(past.done && past.equal);
    assert_eq!(past.bytes_compared, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_stream_diff_mid_scan_mmap_truncation_no_sigbus() {
    let dir = make_temp_dir("diff_truncate");
    let fa = write_file(&dir, "trunc_a.bin", &vec![0xAA; 16_384]);
    let fb = write_file(&dir, "trunc_b.bin", &vec![0xAA; 16_384]);
    let mut ha = open_handle(&fa, BackingMode::Mmap);
    let mut hb = open_handle(&fb, BackingMode::Mmap);
    let cancel = AtomicBool::new(false);

    // Truncate file A mid-scan from inside the progress callback after chunk 1!
    let fa_clone = fa.clone();
    let truncated = AtomicBool::new(false);
    let mut cb = |_done: u64, _total: u64| {
        if !truncated.swap(true, Ordering::SeqCst) {
            let f = std::fs::OpenOptions::new().write(true).open(&fa_clone).unwrap();
            f.set_len(2048).unwrap();
        }
    };

    let res = stream_diff_handles(
        &mut ha,
        0,
        None,
        &mut hb,
        0,
        None,
        DiffBudget {
            chunk_bytes: 1024,
            max_scan_bytes: 0,
            timeout_ms: 0,
            ..Default::default()
        },
        &cancel,
        Some(&mut cb),
    )
    .unwrap();
    assert!(res.done);
    assert_eq!(res.stop_reason, DiffStopReason::Eof);
    assert!(res.bytes_compared <= 2048);
    assert!(!res.equal);
    assert!(res.tail_b_bytes > 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_engine_compare_slots_jump_diff_and_close_invalidation() {
    let dir = make_temp_dir("engine_compare");
    let mut a = vec![0x00u8; 512];
    let mut b = vec![0x00u8; 512];
    b[40] = 0x01;
    b[200] = 0x02;
    let fa = write_file(&dir, "a.bin", &a);
    let fb = write_file(&dir, "b.bin", &b);

    let mut engine = FileEngine::new(dir.clone(), 4096);
    let sa = engine
        .open_slot_with_options(&fa, None, Some(BackingMode::Snapshot), None, true)
        .unwrap()
        .slot_id;
    let sb = engine
        .open_slot_with_options(&fb, None, Some(BackingMode::Snapshot), None, false)
        .unwrap()
        .slot_id;

    let cancel = Arc::new(AtomicBool::new(false));
    let res = engine
        .compare_slots(sa, 0, None, sb, 0, None, DiffBudget::default(), &cancel, None)
        .unwrap();
    assert_eq!(res.diffs.len(), 2);
    assert!(engine.compare_state.is_some());

    // Initial active_diff_index is Some(0), so jump_diff(true) advances to index 1 (offset 200), then wraps to 0 (offset 40)
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), Some((sa, 200)));
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), Some((sa, 40)));
    assert_eq!(engine.jump_diff(false, 16, 10).unwrap(), Some((sa, 200)));

    // Focusing sb jumps within sb
    engine.focus_slot(sb).unwrap();
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), Some((sb, 40)));

    // Closing sb invalidates compare_state cleanly
    engine.close_slot(sb).unwrap();
    assert!(engine.compare_state.is_none());
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), None);

    a[0] = 1; // keep mut silence avoided if needed
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn test_stream_diff_bounded_remaining_len_and_exact_budget_eof() {
    let dir = make_temp_dir("diff_bounded_exact_eof");
    let mut a = vec![0x10u8; 1000];
    let mut b = vec![0x10u8; 1000];
    b[50] = 0xAA;
    b[150] = 0xBB;
    // Differences beyond the bounded [0, 200) window MUST NOT be scanned on resume
    b[250] = 0xCC;
    b[500] = 0xDD;
    let fa = write_file(&dir, "a.bin", &a);
    let fb = write_file(&dir, "b.bin", &b);

    let mut ha = open_handle(&fa, BackingMode::PagedPread);
    let mut hb = open_handle(&fb, BackingMode::PagedPread);
    let cancel = AtomicBool::new(false);

    // Bounded pagination: [0, 200) with 70-byte scan budget
    let mut off_a = 0u64;
    let mut off_b = 0u64;
    let mut rem_a = Some(200u64);
    let mut rem_b = Some(200u64);
    let mut seen: Vec<(u64, u64)> = Vec::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let r = stream_diff_handles(
            &mut ha,
            off_a,
            rem_a,
            &mut hb,
            off_b,
            rem_b,
            DiffBudget {
                max_diffs: 50,
                max_scan_bytes: 70,
                timeout_ms: 0,
                chunk_bytes: 70,
                preview_bytes: 8,
            },
            &cancel,
            None,
        )
        .unwrap();
        for d in &r.diffs {
            seen.push((d.offset_a, d.len));
        }
        if pages == 1 {
            assert!(!r.done);
            assert_eq!(r.remaining_len_a, 130);
            assert_eq!(r.remaining_len_b, 130);
        }
        if r.done {
            assert_eq!(r.remaining_len_a, 0);
            assert_eq!(r.remaining_len_b, 0);
            assert_eq!(r.stop_reason, DiffStopReason::Eof);
            break;
        }
        off_a = r.next_offset_a.unwrap();
        off_b = r.next_offset_b.unwrap();
        rem_a = Some(r.remaining_len_a);
        rem_b = Some(r.remaining_len_b);
        assert!(pages < 10, "bounded diff pagination stalled");
    }
    assert_eq!(seen, vec![(50, 1), (150, 1)]);

    // Exact-budget EOF: identical 64-byte slice with max_scan_bytes == 64
    let r_eq = stream_diff_handles(
        &mut ha,
        0,
        Some(40),
        &mut hb,
        0,
        Some(40),
        DiffBudget {
            max_diffs: 50,
            max_scan_bytes: 40,
            timeout_ms: 0,
            chunk_bytes: 40,
            preview_bytes: 8,
        },
        &cancel,
        None,
    )
    .unwrap();
    assert!(r_eq.done);
    assert!(r_eq.equal);
    assert_eq!(r_eq.stop_reason, DiffStopReason::Eof);
    assert!(!r_eq.open_run_split);
    assert_eq!(r_eq.remaining_len_a, 0);

    // Exact-budget EOF with a diff run touching the final byte (49..51 has diff at 50)
    let r_touch = stream_diff_handles(
        &mut ha,
        49,
        Some(2),
        &mut hb,
        49,
        Some(2),
        DiffBudget {
            max_diffs: 50,
            max_scan_bytes: 2,
            timeout_ms: 0,
            chunk_bytes: 2,
            preview_bytes: 8,
        },
        &cancel,
        None,
    )
    .unwrap();
    assert!(r_touch.done);
    assert_eq!(r_touch.stop_reason, DiffStopReason::Eof);
    assert!(!r_touch.open_run_split);
    assert_eq!(r_touch.diffs.len(), 1);
    assert_eq!(r_touch.diffs[0].offset_a, 50);

    a[0] = 0;
    let _ = a;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_stream_diff_single_side_short_read_preserves_intact_tail() {
    let dir = make_temp_dir("diff_single_short_read");
    let data = vec![0x33u8; 16_384];
    let fa = write_file(&dir, "a.bin", &data);
    let fb = write_file(&dir, "b.bin", &data);

    let mut ha = open_handle(&fa, BackingMode::PagedPread);
    let mut hb = open_handle(&fb, BackingMode::PagedPread);
    // Externally truncate ONLY file B to 100 bytes after handles captured 16_384
    std::fs::OpenOptions::new()
        .write(true)
        .open(&fb)
        .unwrap()
        .set_len(100)
        .unwrap();

    let cancel = AtomicBool::new(false);
    let r = stream_diff_handles(
        &mut ha,
        0,
        None,
        &mut hb,
        0,
        None,
        DiffBudget {
            max_diffs: 50,
            max_scan_bytes: 0,
            timeout_ms: 0,
            chunk_bytes: 4096,
            preview_bytes: 8,
        },
        &cancel,
        None,
    )
    .unwrap();
    assert!(r.done);
    assert!(!r.equal);
    assert_eq!(r.bytes_compared, 100);
    assert_eq!(r.file_size_a, 16_384);
    assert_eq!(r.file_size_b, 100);
    assert_eq!(r.tail_a_bytes, 16_284);
    assert_eq!(r.tail_b_bytes, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cross_slot_backward_pagination_and_per_target_byte_range() {
    let dir = make_temp_dir("cross_slot_bwd_range");
    let p1 = write_file(&dir, "s1.bin", b"XX_TOK_11_TOK_22_YY");
    let p2 = write_file(&dir, "s2.bin", b"AA_TOK_33_TOK_44_BB");
    let p3 = write_file(&dir, "s3.bin", b"ZZ_TOK_55_WW");

    let mut engine = FileEngine::new(dir.clone(), 16 * 1024);
    let s1 = engine
        .open_slot_with_options(&p1, None, Some(BackingMode::Snapshot), None, true)
        .unwrap()
        .slot_id;
    let s2 = engine
        .open_slot_with_options(&p2, None, Some(BackingMode::PagedPread), None, false)
        .unwrap()
        .slot_id;
    let s3 = engine
        .open_slot_with_options(&p3, None, Some(BackingMode::Snapshot), None, false)
        .unwrap()
        .slot_id;

    let cancel = Arc::new(AtomicBool::new(false));
    let full = engine
        .stream_search_slots(
            SearchScope::ExplicitSlots(vec![s1, s2, s3]),
            "TOK",
            QueryMode::Text,
            None,
            None,
            SearchDirection::Backward,
            SearchBudget {
                max_matches: 50,
                max_scan_bytes: 0,
                timeout_ms: 0,
                chunk_bytes: 8,
                overlap_bytes: 4,
                include_preview: false,
            },
            &cancel,
            None,
        )
        .unwrap();
    assert!(full.done);
    assert_eq!(full.stop_reason, SearchStopReason::Bof);
    assert_eq!(full.matches.len(), 5);

    // Paginate backward with max_matches = 2 across all 3 slots
    let mut paged = Vec::new();
    let mut resume_slot = None;
    let mut start_off = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        let r = engine
            .stream_search_slots(
                SearchScope::ExplicitSlots(vec![s1, s2, s3]),
                "TOK",
                QueryMode::Text,
                resume_slot,
                start_off,
                SearchDirection::Backward,
                SearchBudget {
                    max_matches: 2,
                    max_scan_bytes: 0,
                    timeout_ms: 0,
                    chunk_bytes: 8,
                    overlap_bytes: 4,
                    include_preview: false,
                },
                &cancel,
                None,
            )
            .unwrap();
        paged.extend(r.matches.iter().map(|m| (m.slot_id, m.matched.start)));
        if r.done {
            assert_eq!(r.stop_reason, SearchStopReason::Bof);
            break;
        }
        resume_slot = r.next_slot_id;
        start_off = r.next_offset;
        assert!(pages < 10, "backward cross-slot pagination stalled");
    }
    let full_pairs: Vec<_> = full.matches.iter().map(|m| (m.slot_id, m.matched.start)).collect();
    assert_eq!(paged, full_pairs);

    // Stud 1: Per-target ByteRange on CrossSlotTarget excludes matches outside [0, 8) / [8, 18)
    let mut targets = engine
        .prepare_cross_slot_targets(&SearchScope::ExplicitSlots(vec![s1, s2]))
        .unwrap();
    targets[0].range = Some(ByteRange { start: 0, end: Some(8) }); // only first TOK at 3
    targets[1].range = Some(ByteRange { start: 8, end: Some(18) }); // only second TOK at 10
    let ranged = hexing_unit::cross_slot::stream_search_slots(
        &targets,
        "TOK",
        QueryMode::Text,
        None,
        None,
        SearchDirection::Forward,
        SearchBudget::default(),
        &cancel,
        None,
    )
    .unwrap();
    let ranged_pairs: Vec<_> = ranged
        .matches
        .iter()
        .map(|m| (m.slot_id, m.matched.start))
        .collect();
    assert_eq!(ranged_pairs, vec![(s1, 3), (s2, 10)]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_derived_slot_validation_focus_eviction_and_self_diff_jump() {
    let dir = make_temp_dir("derived_val_and_self_diff");
    let f1 = write_file(&dir, "f1.bin", &[0x11u8; 600]);
    let mut engine = FileEngine::new(dir.clone(), 800);
    let s1 = engine
        .open_slot_with_options(&f1, None, Some(BackingMode::Snapshot), None, true)
        .unwrap()
        .slot_id;

    // Label / producer length validation
    let long_str = "x".repeat(200);
    assert!(engine
        .open_derived_slot(
            &long_str,
            Arc::new(vec![1u8; 16]),
            SlotOrigin { source_slot: None, source_range: None, producer: "p".into() },
            false,
        )
        .is_err());
    assert!(engine
        .open_derived_slot(
            "ok",
            Arc::new(vec![1u8; 16]),
            SlotOrigin { source_slot: None, source_range: None, producer: long_str },
            false,
        )
        .is_err());

    // Opening a derived slot with focus=true under tight RAM cap evicts outgoing Focus Slot s1
    let mut payload = vec![0xAAu8; 500];
    payload[250] = 0xBB;
    let opened = engine
        .open_derived_slot(
            "extracted",
            Arc::new(payload),
            SlotOrigin {
                source_slot: Some(s1),
                source_range: Some(ByteRange { start: 0, end: Some(500) }),
                producer: "plugin.extract".into(),
            },
            true,
        )
        .unwrap();
    assert_eq!(opened.evicted_slots, vec![s1]);
    let s2 = opened.slot_id;
    assert_eq!(engine.slots.focus_id(), Some(s2));

    // Self-diff on s2 ([0, 200) vs [200, 400)): diff at offset_a=50, offset_b=250
    let cancel = Arc::new(AtomicBool::new(false));
    let res = engine
        .compare_slots(s2, 0, Some(200), s2, 200, Some(200), DiffBudget::default(), &cancel, None)
        .unwrap();
    assert_eq!(res.diffs.len(), 1);
    assert_eq!(res.diffs[0].offset_a, 50);
    assert_eq!(res.diffs[0].offset_b, 250);
    // Deterministic self-diff jump lands on offset_a (50), not alternating unpredictably
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), Some((s2, 50)));
    assert_eq!(engine.jump_diff(true, 16, 10).unwrap(), Some((s2, 50)));

    // Marking slot stale invalidates compare_state cleanly
    engine.slots.resolve_target_mut(Some(s2)).unwrap().stale = true;
    engine.invalidate_stale_compare_state();
    assert!(engine.compare_state.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}
