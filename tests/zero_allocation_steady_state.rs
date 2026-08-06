//! Zero-Allocation Dynamic Steady-State Profiler
//!
//! Asserts programmatically that steady-state TUI rendering hot-paths
//! (`ViewTransformer::transform()` and `fill_pane_spans()`) perform
//! EXACTLY ZERO heap allocations across 10,000 dynamic frames.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use hexing_unit::buffered_file::GrepMatch;
use hexing_unit::config::Theme;
use hexing_unit::transformer::{HexSymbolTransformer, PlainTextTransformer, ViewTransformer};
use ratatui::text::Span;

mod common;

struct TrackingAllocator;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRACKING_ENABLED: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACKING_ENABLED.with(|c| c.get()) {
            ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout); }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if TRACKING_ENABLED.with(|c| c.get()) {
            ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: TrackingAllocator = TrackingAllocator;

/// RAII Guard that enables allocation tracking on the current thread for its scope.
pub struct AllocationGuard;

impl AllocationGuard {
    pub fn new() -> Self {
        TRACKING_ENABLED.with(|c| c.set(true));
        ALLOC_COUNT.store(0, Ordering::SeqCst);
        AllocationGuard
    }
}

impl Default for AllocationGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AllocationGuard {
    fn drop(&mut self) {
        TRACKING_ENABLED.with(|c| c.set(false));
    }
}

#[test]
fn test_steady_state_zero_allocations_dynamic() {
    let theme = Theme::default();
    let max_payload = common::create_test_payload(65536);
    let sample_matches = common::create_sample_matches();

    let mut hex_transformer = HexSymbolTransformer::new();
    let mut plain_transformer = PlainTextTransformer::new();

    // 1. Max-Capacity Warmup Phase (Frame 1)
    let _ = ViewTransformer::transform(
        &mut hex_transformer,
        &max_payload,
        64,
        0,
        100,
        &sample_matches,
        Some(0),
    );
    let _ = ViewTransformer::transform(
        &mut plain_transformer,
        &max_payload,
        64,
        0,
        100,
        &sample_matches,
        Some(0),
    );

    // Pre-allocate caller scratch vector buffer to worst-case capacity
    let mut scratch: Vec<Span<'static>> = Vec::with_capacity(512);

    fn as_scratch_mut<'a, 'b>(vec: &'a mut Vec<Span<'static>>) -> &'a mut Vec<Span<'b>> {
        unsafe { std::mem::transmute(vec) }
    }

    for pane_idx in 0..hex_transformer.panes().len() {
        for line_idx in 0..hex_transformer.line_count() {
            hex_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
            scratch.clear();
        }
    }

    for pane_idx in 0..plain_transformer.panes().len() {
        for line_idx in 0..plain_transformer.line_count() {
            plain_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
            scratch.clear();
        }
    }

    // 2. Dynamic Steady-State Benchmarking (Frames 2..10,000)
    {
        let _guard = AllocationGuard::new();

        for i in 2..=10_000 {
            let offset = (i * 16) as u64;
            let cursor = offset + (i % 32) as u64;
            let cols = if i % 2 == 0 { 16 } else { 32 };
            let active_match = if i % 3 == 0 { Some(0) } else { None };
            let active_matches: &[GrepMatch] = if i % 4 == 0 { &sample_matches } else { &[] };

            // Dynamic transformation pass
            let _ = ViewTransformer::transform(
                &mut hex_transformer,
                &max_payload[0..1024],
                cols,
                offset,
                cursor,
                active_matches,
                active_match,
            );

            // Dynamic span extraction pass for HexSymbolTransformer
            for pane_idx in 0..hex_transformer.panes().len() {
                for line_idx in 0..hex_transformer.line_count() {
                    hex_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
                    scratch.clear();
                }
            }

            let _ = ViewTransformer::transform(
                &mut plain_transformer,
                &max_payload[0..1024],
                cols,
                offset,
                cursor,
                active_matches,
                active_match,
            );

            // Dynamic span extraction pass for PlainTextTransformer
            for pane_idx in 0..plain_transformer.panes().len() {
                for line_idx in 0..plain_transformer.line_count() {
                    plain_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
                    scratch.clear();
                }
            }
        }
    }

    // 3. Programmatic Zero-Allocation Assertion
    let alloc_count = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(
        alloc_count, 0,
        "Steady-state TUI rendering executed {} heap allocation(s) during hot-path loop!",
        alloc_count
    );
}
