//! Zero-Allocation Dynamic Steady-State Profiler
//!
//! Asserts programmatically that steady-state TUI rendering hot-paths
//! (`ViewTransformer::transform()` and `fill_pane_spans()`) perform
//! EXACTLY ZERO heap allocations across dynamic frames for both built-in
//! transformers and dynamic C-ABI `PluginTransformer` instances.

use std::alloc::{GlobalAlloc, Layout, System};
use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hexing_unit::abi::{
    FFIByteSource, FFIMatchRange, FFIPluginManifest, FFIPluginVTable, FFISlice, FFIStatus, HEXING_ABI_VERSION,
};
use hexing_unit::buffered_file::GrepMatch;
use hexing_unit::config::{PaneKind, PaneMetadata, PaneWidth, Theme};
use hexing_unit::plugin::{NativePlugin, PluginDescriptor, PluginTransformer};
use hexing_unit::transformer::{DiffHighlightRange, HexSymbolTransformer, PlainTextTransformer, ViewTransformer};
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

fn make_mock_plugin_transformer() -> (PluginTransformer, Box<u32>) {
    static PANE0_LINE: &[u8] = b"0000000000000000-000000000000000f";
    static PANE1_LINE: &[u8] = b"DEADBEEF CAFEBABE 01234567 89ABCDEF";
    static AGENT_LINE: &[u8] = b"# VIEWPORT: mock\nOffset\tDecoded\n0000000000000000\tDEADBEEF\n";

    unsafe extern "C" fn mock_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
    unsafe extern "C" fn mock_create(_: *mut *mut c_void) -> FFIStatus { FFIStatus::OK }
    unsafe extern "C" fn mock_destroy(_: *mut c_void) -> FFIStatus { FFIStatus::OK }
    unsafe extern "C" fn mock_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus {
        unsafe { *out = t; }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_align(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus {
        unsafe { *out = o; }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_coords(
        _: *const c_void,
        _: u64,
        _: u64,
        _: u64,
        r: *mut u64,
        c: *mut u64,
    ) -> FFIStatus {
        unsafe {
            *r = 0;
            *c = 0;
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_transform(
        _: *mut c_void,
        _: *const u8,
        _: u64,
        _: u64,
        _: u64,
        _: u64,
        _: *const FFIMatchRange,
        _: u64,
        _: i64,
        source: *const FFIByteSource,
    ) -> FFIStatus {
        if !source.is_null() {
            let src = unsafe { &*source };
            if let Some(read_at) = src.read_at {
                let mut stack_buf = [0u8; 64];
                let mut out_read = 0u64;
                let _ = unsafe { read_at(src.ctx, 0, stack_buf.as_mut_ptr(), 64, &mut out_read) };
            }
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_line_count(_: *const c_void, out: *mut u64) -> FFIStatus {
        unsafe { *out = 16; }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_get_pane_line(
        _: *const c_void,
        pane_idx: u64,
        _line_idx: u64,
        out: *mut FFISlice,
    ) -> FFIStatus {
        let bytes = if pane_idx == 0 { PANE0_LINE } else { PANE1_LINE };
        unsafe {
            *out = FFISlice {
                ptr: bytes.as_ptr(),
                len: bytes.len() as u64,
            };
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_get_agent_repr(_: *const c_void, out: *mut FFISlice) -> FFIStatus {
        unsafe {
            *out = FFISlice {
                ptr: AGENT_LINE.as_ptr(),
                len: AGENT_LINE.len() as u64,
            };
        }
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_invoke_tool(
        _: *mut c_void,
        _: *const u8,
        _: u64,
        _: u64,
        _: FFISlice,
        _: FFISlice,
        _: *mut FFISlice,
        _: *const FFIByteSource,
    ) -> FFIStatus {
        FFIStatus::OK
    }
    unsafe extern "C" fn mock_free_slice(_: *mut FFISlice) {}

    let vtable = FFIPluginVTable {
        abi_version: HEXING_ABI_VERSION,
        _padding0: 0,
        manifest: mock_manifest,
        create: mock_create,
        destroy: mock_destroy,
        calculate_cols: mock_cols,
        align_to_row_start: mock_align,
        offset_to_local_coords: mock_coords,
        transform: mock_transform,
        line_count: mock_line_count,
        get_pane_line: mock_get_pane_line,
        get_agent_representation: mock_get_agent_repr,
        invoke_tool: mock_invoke_tool,
        free_slice: mock_free_slice,
    };

    let desc = PluginDescriptor {
        id: "plugin.zero_alloc_mock".to_string(),
        name: "Zero Alloc Mock".to_string(),
        description: "In-process C-ABI mock for steady-state zero-alloc profiling".to_string(),
        file_path: PathBuf::from("mock.so"),
        mcp_tool_json_schema: "{}".to_string(),
        panes: vec![
            PaneMetadata {
                id: Cow::Owned("offset".to_string()),
                header: Cow::Owned("Offset".to_string()),
                suggested_width: PaneWidth::Fixed(33),
                kind: PaneKind::Header,
                worst_case_chars_per_row: |_| 33,
            },
            PaneMetadata {
                id: Cow::Owned("decoded".to_string()),
                header: Cow::Owned("Decoded".to_string()),
                suggested_width: PaneWidth::Proportional(1),
                kind: PaneKind::Content,
                worst_case_chars_per_row: |cols| cols * 2,
            },
        ],
        is_builtin: false,
    };

    let mut inst = Box::new(42u32);
    let inst_ptr = (&mut *inst) as *mut u32 as *mut c_void;
    let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
    (PluginTransformer::new(plugin), inst)
}

#[test]
fn test_steady_state_zero_allocations_dynamic() {
    let theme = Theme::default();
    let max_payload = common::create_test_payload(65536);
    let sample_matches = common::create_sample_matches();

    let mut adversarial_payload = Vec::with_capacity(1024);
    for idx in 0..1024 {
        let b = match idx % 6 {
            0 => b'"',
            1 => b'\\',
            2 => b'\t',
            3 => b':',
            4 => b'-',
            _ => b'\n',
        };
        adversarial_payload.push(b);
    }

    let mut hex_transformer = HexSymbolTransformer::new();
    let mut plain_transformer = PlainTextTransformer::new();
    let (mut plugin_transformer, _plugin_inst_guard) = make_mock_plugin_transformer();

    let sample_diffs = [
        DiffHighlightRange { start: 16, end: 24, active: true },
        DiffHighlightRange { start: 64, end: 80, active: false },
        DiffHighlightRange { start: 256, end: 272, active: false },
    ];
    hex_transformer.set_diff_highlights(&sample_diffs);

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
    let backing_handle =
        hexing_unit::backing::BackingReadHandle::from_shared_bytes(Arc::new(max_payload.clone()));
    let _ = ViewTransformer::transform_bounded_with_source(
        &mut plugin_transformer,
        &max_payload,
        64,
        64,
        0,
        100,
        &sample_matches,
        Some(0),
        Some(&backing_handle),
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

    for pane_idx in 0..plugin_transformer.panes().len() {
        for line_idx in 0..plugin_transformer.line_count() {
            plugin_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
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

            let frame_slice: &[u8] = if i % 5 == 0 {
                &adversarial_payload
            } else {
                &max_payload[0..1024]
            };

            // Dynamic diff-highlight update + transformation pass
            let frame_diffs = [
                DiffHighlightRange { start: offset, end: offset + 8, active: i % 2 == 0 },
                DiffHighlightRange { start: offset + 32, end: offset + 48, active: false },
            ];
            if i % 3 == 0 {
                hex_transformer.set_diff_highlights(&frame_diffs);
            } else {
                hex_transformer.set_diff_highlights(&[]);
            }
            let _ = ViewTransformer::transform(
                &mut hex_transformer,
                frame_slice,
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
                frame_slice,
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

            // Dynamic transformation + span extraction pass for C-ABI PluginTransformer (with real ByteSource!)
            let _ = ViewTransformer::transform_bounded_with_source(
                &mut plugin_transformer,
                &max_payload[0..1024],
                cols,
                64,
                offset,
                cursor,
                active_matches,
                active_match,
                Some(&backing_handle),
            );
            let _ = plugin_transformer.id();
            let _ = plugin_transformer.get_agent_representation();

            for pane_idx in 0..plugin_transformer.panes().len() {
                for line_idx in 0..plugin_transformer.line_count() {
                    plugin_transformer.fill_pane_spans(pane_idx, line_idx, &theme, as_scratch_mut(&mut scratch));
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

    // 3. Verify 1 MiB PagedPread read-ahead window caches reads & slides with 0 heap allocations
    verify_paged_pread_window_cache_and_zero_alloc_slide();

    // 4. Verify FileEngine::transform_active_view scrolling from a diff-free viewport into a
    //    dense 256-run alternating-byte diff executes with 0 heap allocations!
    verify_engine_dense_diff_scroll_zero_alloc();
}

fn verify_engine_dense_diff_scroll_zero_alloc() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "hexing_zero_alloc_diff_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let path_a = tmp_dir.join("dense_a.bin");
    let path_b = tmp_dir.join("dense_b.bin");
    let bytes_a = vec![0x41u8; 2048];
    let mut bytes_b = bytes_a.clone();
    for i in 0..256 {
        bytes_b[512 + i * 2] = 0x5Au8;
    }
    std::fs::write(&path_a, &bytes_a).unwrap();
    std::fs::write(&path_b, &bytes_b).unwrap();

    let mut engine = hexing_unit::engine::FileEngine::new(tmp_dir.clone(), 4096);
    engine.open_file(&path_a).unwrap();
    let sa = engine.slots.focus_id().unwrap();
    engine.open_file(&path_b).unwrap();
    let sb = engine.slots.focus_id().unwrap();
    engine.focus_slot(sa).unwrap();

    // Warmup frame on diff-free [0..256)
    engine.cursor_offset = 0;
    engine.transform_active_view(16, 16);

    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let budget = hexing_unit::diff_stream::DiffBudget {
        max_diffs: hexing_unit::config::layout_consts::TUI_DIFF_MAX_RUNS,
        ..hexing_unit::diff_stream::DiffBudget::default()
    };
    let cmp_res = engine
        .compare_slots(sa, 0, None, sb, 0, None, budget, &cancel, None)
        .unwrap();
    assert_eq!(cmp_res.diffs.len(), 256);

    // Warmup frame at [0..256) (0 diffs intersecting viewport), then scroll into dense [512..1024)
    engine.transform_active_view(16, 16);
    {
        let _guard = AllocationGuard::new();
        for step in 0..16u64 {
            let off = 512 + step * 32;
            let _ = engine.handle_signal(
                hexing_unit::engine::EngineSignal::JumpToOffset(off),
                16,
                16,
            );
            engine.transform_active_view(16, 16);
        }
    }
    let dense_allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert_eq!(
        dense_allocs, 0,
        "Dense 256-run diff scroll inside FileEngine::transform_active_view performed {} heap allocation(s)!",
        dense_allocs
    );
}

fn verify_paged_pread_window_cache_and_zero_alloc_slide() {
    use hexing_unit::backing::{BackingConfig, BackingMode, FileBacking};
    use hexing_unit::buffered_file::BufferedFileView;
    use std::io::Write;

    let path = std::env::temp_dir().join("hexing_zero_alloc_pread_window.bin");
    let mut payload = vec![b'A'; 256 * 1024];
    payload[0..8].copy_from_slice(b"INITIAL!");
    std::fs::write(&path, &payload).unwrap();

    let backing = FileBacking::open(
        &path,
        &BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        },
    )
    .unwrap();
    let mut view = BufferedFileView::from_backing(backing, 64, 0).unwrap();
    assert_eq!(&view.active_bytes()[..8], b"INITIAL!");

    // Mutate file on disk without invalidating window -> cached window must serve old bytes (0 preads)
    {
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.write_all(b"MUTATED!").unwrap();
    }
    view.set_viewport_start(16).unwrap();
    view.set_viewport_start(0).unwrap();
    assert_eq!(&view.active_bytes()[..8], b"INITIAL!");

    // Steady-state slides inside the cached window must perform ZERO heap allocations
    {
        let _guard = AllocationGuard::new();
        for _ in 0..200 {
            let _ = view.slide_view_by_bytes(16, true).unwrap();
        }
        for _ in 0..200 {
            let _ = view.slide_view_by_bytes(-16, true).unwrap();
        }
        let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
        assert_eq!(
            allocs, 0,
            "PagedPread in-window slide_view_by_bytes must execute with 0 heap allocations, got {}",
            allocs
        );
    }

    // After invalidate_read_window(), reload must observe the mutated disk bytes
    view.invalidate_read_window();
    view.set_viewport_start(0).unwrap();
    assert_eq!(&view.active_bytes()[..8], b"MUTATED!");

    let _ = std::fs::remove_file(&path);
}
