//! Lock-free streaming binary diff engine directly over any two [`BackingReadHandle`]s.
//!
//! Supports all four backing combinations (`HeapSnapshot`/`Mmap`/`PagedPread` x 2),
//! mid-scan `Mmap -> Pread` truncation downgrades without `SIGBUS`, O(1) self-equality
//! short-circuit, block-level SIMD equality skips (`DIFF_SIMD_BLOCK_BYTES`), coalesced
//! differing runs across chunk boundaries, and exact budget/cancel resumption.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backing::BackingReadHandle;
use crate::config::{
    DEFAULT_DIFF_CHUNK_BYTES, DEFAULT_DIFF_PREVIEW_BYTES, DEFAULT_MCP_DIFF_MAX_RUNS,
    DEFAULT_MCP_DIFF_MAX_SCAN_BYTES, DEFAULT_MCP_DIFF_TIMEOUT_MS, DIFF_INTERRUPT_BLOCK_MASK,
    DIFF_SAME_FILE_REUSE_WINDOW_BYTES, DIFF_SIMD_BLOCK_BYTES, DIFF_SUBBLOCK_SIMD_BYTES,
    MAX_DIFF_PREVIEW_BYTES, MAX_STREAM_CHUNK_BYTES,
};
pub use crate::toon::encode_hex_lower;
use crate::{os_io, Result};

/// A single contiguous run of differing bytes between stream A and stream B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRun {
    pub offset_a: u64,
    pub offset_b: u64,
    pub len: u64,
    pub preview_a: Vec<u8>,
    pub preview_b: Vec<u8>,
}

/// Resource & slicing budget controlling a single [`stream_diff_handles`] invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffBudget {
    pub max_diffs: usize,
    pub max_scan_bytes: u64,
    pub timeout_ms: u64,
    pub chunk_bytes: usize,
    pub preview_bytes: usize,
}

impl Default for DiffBudget {
    fn default() -> Self {
        Self {
            max_diffs: DEFAULT_MCP_DIFF_MAX_RUNS,
            max_scan_bytes: DEFAULT_MCP_DIFF_MAX_SCAN_BYTES,
            timeout_ms: DEFAULT_MCP_DIFF_TIMEOUT_MS,
            chunk_bytes: DEFAULT_DIFF_CHUNK_BYTES,
            preview_bytes: DEFAULT_DIFF_PREVIEW_BYTES,
        }
    }
}

/// Terminal reason explaining why [`stream_diff_handles`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffStopReason {
    Eof,
    DiffLimit,
    Budget,
    Cancelled,
}

impl DiffStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Eof => "eof",
            Self::DiffLimit => "diff_limit",
            Self::Budget => "budget",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Resumable binary comparison result returned by [`stream_diff_handles`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDiffResult {
    pub diffs: Vec<DiffRun>,
    pub bytes_compared: u64,
    pub start_offset_a: u64,
    pub start_offset_b: u64,
    pub next_offset_a: Option<u64>,
    pub next_offset_b: Option<u64>,
    pub remaining_len_a: u64,
    pub remaining_len_b: u64,
    pub tail_a_bytes: u64,
    pub tail_b_bytes: u64,
    pub equal: bool,
    pub open_run_split: bool,
    pub stop_reason: DiffStopReason,
    pub done: bool,
    pub file_size_a: u64,
    pub file_size_b: u64,
}

struct DualMadviseGuard {
    handle_a: BackingReadHandle,
    start_a: u64,
    len_a: u64,
    handle_b: Option<BackingReadHandle>,
    start_b: u64,
    len_b: u64,
}

impl DualMadviseGuard {
    fn enter(
        handle_a: &BackingReadHandle,
        start_a: u64,
        handle_b: &BackingReadHandle,
        start_b: u64,
        compare_len: u64,
        same_file: bool,
    ) -> Self {
        handle_a.advise_sequential_range(start_a, compare_len);
        let second = if same_file && start_a == start_b {
            None
        } else {
            handle_b.advise_sequential_range(start_b, compare_len);
            Some(handle_b.clone())
        };
        Self {
            handle_a: handle_a.clone(),
            start_a,
            len_a: compare_len,
            handle_b: second,
            start_b,
            len_b: compare_len,
        }
    }
}

impl Drop for DualMadviseGuard {
    fn drop(&mut self) {
        self.handle_a.advise_normal_range(self.start_a, self.len_a);
        if let Some(hb) = &self.handle_b {
            hb.advise_normal_range(self.start_b, self.len_b);
        }
    }
}

enum ChunkDiffOutcome {
    Complete(usize),
    DiffLimit(usize),
    Interrupted { consumed: usize, cancelled: bool },
}

struct DiffScanState {
    diffs: Vec<DiffRun>,
    open_run: Option<DiffRun>,
    pos: u64,
    bytes_compared: u64,
    start_a: u64,
    start_b: u64,
    rem_len_a: u64,
    rem_len_b: u64,
    file_size_a: u64,
    file_size_b: u64,
    deadline: Option<Instant>,
}

impl DiffScanState {
    fn new(
        handle_a: &BackingReadHandle,
        offset_a: u64,
        len_a: Option<u64>,
        handle_b: &BackingReadHandle,
        offset_b: u64,
        len_b: Option<u64>,
        budget: DiffBudget,
    ) -> Self {
        let file_size_a = handle_a.file_size();
        let file_size_b = handle_b.file_size();
        let start_a = offset_a.min(file_size_a);
        let start_b = offset_b.min(file_size_b);
        let avail_a = file_size_a.saturating_sub(start_a);
        let avail_b = file_size_b.saturating_sub(start_b);
        let deadline = if budget.timeout_ms > 0 {
            Some(Instant::now() + Duration::from_millis(budget.timeout_ms))
        } else {
            None
        };
        Self {
            diffs: Vec::new(),
            open_run: None,
            pos: 0,
            bytes_compared: 0,
            start_a,
            start_b,
            rem_len_a: len_a.map(|l| l.min(avail_a)).unwrap_or(avail_a),
            rem_len_b: len_b.map(|l| l.min(avail_b)).unwrap_or(avail_b),
            file_size_a,
            file_size_b,
            deadline,
        }
    }

    #[inline]
    fn compare_len(&self) -> u64 {
        self.rem_len_a.min(self.rem_len_b)
    }

    #[inline]
    fn budget_remaining(&self, budget: DiffBudget) -> u64 {
        if budget.max_scan_bytes == 0 {
            u64::MAX
        } else {
            budget.max_scan_bytes.saturating_sub(self.bytes_compared)
        }
    }

    #[inline]
    fn timed_out(&self) -> bool {
        self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    fn flush_open_run(&mut self) -> bool {
        if let Some(run) = self.open_run.take() {
            self.diffs.push(run);
            return true;
        }
        false
    }

    fn finalize(mut self, stop_reason: DiffStopReason, split_on_flush: bool) -> StreamDiffResult {
        let had_open = self.flush_open_run();
        let open_run_split = split_on_flush && had_open;
        let cmp_len = self.compare_len();
        let tail_a_bytes = self.rem_len_a.saturating_sub(cmp_len);
        let tail_b_bytes = self.rem_len_b.saturating_sub(cmp_len);
        let done = stop_reason == DiffStopReason::Eof;
        let equal = done && self.diffs.is_empty() && tail_a_bytes == 0 && tail_b_bytes == 0;
        let (next_offset_a, next_offset_b) = if done {
            (None, None)
        } else {
            (
                Some(self.start_a.saturating_add(self.pos)),
                Some(self.start_b.saturating_add(self.pos)),
            )
        };
        StreamDiffResult {
            diffs: self.diffs,
            bytes_compared: self.bytes_compared,
            start_offset_a: self.start_a,
            start_offset_b: self.start_b,
            next_offset_a,
            next_offset_b,
            remaining_len_a: self.rem_len_a.saturating_sub(self.pos),
            remaining_len_b: self.rem_len_b.saturating_sub(self.pos),
            tail_a_bytes,
            tail_b_bytes,
            equal,
            open_run_split,
            stop_reason,
            done,
            file_size_a: self.file_size_a,
            file_size_b: self.file_size_b,
        }
    }
}

fn sanitize_diff_budget(mut budget: DiffBudget) -> DiffBudget {
    if budget.chunk_bytes == 0 {
        budget.chunk_bytes = DEFAULT_DIFF_CHUNK_BYTES;
    } else if budget.chunk_bytes > MAX_STREAM_CHUNK_BYTES {
        budget.chunk_bytes = MAX_STREAM_CHUNK_BYTES;
    }
    if budget.preview_bytes > MAX_DIFF_PREVIEW_BYTES {
        budget.preview_bytes = MAX_DIFF_PREVIEW_BYTES;
    }
    budget
}

fn read_side_slice<'a>(
    handle: &'a BackingReadHandle,
    offset: u64,
    step: usize,
    scratch: &'a mut Vec<u8>,
) -> Result<&'a [u8]> {
    if let Some(full) = handle.borrow_direct_slice() {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(&[]);
        };
        if start >= full.len() {
            return Ok(&[]);
        }
        let end = start.saturating_add(step).min(full.len());
        return Ok(&full[start..end]);
    }
    os_io::try_resize_zeroed_vec(scratch, step)?;
    let n = handle.read_at(offset, &mut scratch[..step])?;
    Ok(&scratch[..n])
}

#[inline]
fn record_mismatch_byte(
    open_run: &mut Option<DiffRun>,
    abs_a: u64,
    abs_b: u64,
    ba: u8,
    bb: u8,
    preview_cap: usize,
) {
    match open_run {
        Some(run) => {
            run.len = run.len.saturating_add(1);
            if run.preview_a.len() < preview_cap {
                run.preview_a.push(ba);
                run.preview_b.push(bb);
            }
        }
        None => {
            let mut preview_a = Vec::with_capacity(preview_cap.min(16));
            let mut preview_b = Vec::with_capacity(preview_cap.min(16));
            if preview_cap > 0 {
                preview_a.push(ba);
                preview_b.push(bb);
            }
            *open_run = Some(DiffRun {
                offset_a: abs_a,
                offset_b: abs_b,
                len: 1,
                preview_a,
                preview_b,
            });
        }
    }
}

#[inline]
fn check_diff_interrupt(cancel_token: &AtomicBool, deadline: Option<Instant>) -> Option<bool> {
    if cancel_token.load(Ordering::Relaxed) {
        return Some(true);
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return Some(false);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn scan_mismatch_subblock(
    a: &[u8],
    b: &[u8],
    offset_in_chunk: usize,
    base_a: u64,
    base_b: u64,
    budget: DiffBudget,
    diffs: &mut Vec<DiffRun>,
    open_run: &mut Option<DiffRun>,
) -> Option<ChunkDiffOutcome> {
    for (idx, (&ba, &bb)) in a.iter().zip(b.iter()).enumerate() {
        let j = offset_in_chunk + idx;
        if ba != bb {
            record_mismatch_byte(
                open_run,
                base_a.saturating_add(j as u64),
                base_b.saturating_add(j as u64),
                ba,
                bb,
                budget.preview_bytes,
            );
        } else if let Some(run) = open_run.take() {
            diffs.push(run);
            if diffs.len() >= budget.max_diffs {
                return Some(ChunkDiffOutcome::DiffLimit(j.saturating_add(1)));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn scan_mismatch_block(
    slice_a: &[u8],
    slice_b: &[u8],
    start: usize,
    end: usize,
    base_a: u64,
    base_b: u64,
    budget: DiffBudget,
    diffs: &mut Vec<DiffRun>,
    open_run: &mut Option<DiffRun>,
) -> Option<ChunkDiffOutcome> {
    let mut k = start;
    while k < end {
        let sub_end = k.saturating_add(DIFF_SUBBLOCK_SIMD_BYTES).min(end);
        if slice_a[k..sub_end] == slice_b[k..sub_end] {
            if let Some(run) = open_run.take() {
                diffs.push(run);
                if diffs.len() >= budget.max_diffs {
                    return Some(ChunkDiffOutcome::DiffLimit(k.saturating_add(1)));
                }
            }
            k = sub_end;
            continue;
        }
        if let Some(early) = scan_mismatch_subblock(
            &slice_a[k..sub_end],
            &slice_b[k..sub_end],
            k,
            base_a,
            base_b,
            budget,
            diffs,
            open_run,
        ) {
            return Some(early);
        }
        k = sub_end;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn compare_chunk_bytes(
    slice_a: &[u8],
    slice_b: &[u8],
    base_a: u64,
    base_b: u64,
    budget: DiffBudget,
    cancel_token: &AtomicBool,
    deadline: Option<Instant>,
    diffs: &mut Vec<DiffRun>,
    open_run: &mut Option<DiffRun>,
) -> ChunkDiffOutcome {
    let common = slice_a.len().min(slice_b.len());
    let mut i = 0usize;
    let mut blk_idx = 0usize;

    while i < common {
        if (blk_idx & DIFF_INTERRUPT_BLOCK_MASK) == 0 {
            if let Some(cancelled) = check_diff_interrupt(cancel_token, deadline) {
                return ChunkDiffOutcome::Interrupted {
                    consumed: i,
                    cancelled,
                };
            }
        }
        blk_idx = blk_idx.saturating_add(1);
        let blk_end = i.saturating_add(DIFF_SIMD_BLOCK_BYTES).min(common);
        if slice_a[i..blk_end] == slice_b[i..blk_end] {
            if let Some(run) = open_run.take() {
                diffs.push(run);
                if diffs.len() >= budget.max_diffs {
                    return ChunkDiffOutcome::DiffLimit(i.saturating_add(1));
                }
            }
            i = blk_end;
            continue;
        }
        if let Some(early) = scan_mismatch_block(
            slice_a, slice_b, i, blk_end, base_a, base_b, budget, diffs, open_run,
        ) {
            return early;
        }
        i = blk_end;
    }

    ChunkDiffOutcome::Complete(common)
}

fn evict_same_file_side(
    handle: &BackingReadHandle,
    cur: u64,
    consumed: u64,
    next_other: u64,
    limit_other: u64,
) {
    let end = cur.saturating_add(consumed);
    if cur >= limit_other || cur >= next_other.saturating_add(DIFF_SAME_FILE_REUSE_WINDOW_BYTES) {
        handle.drop_page_cache_range(cur, consumed);
        return;
    }
    let before = end.min(next_other);
    if before > cur {
        handle.drop_page_cache_range(cur, before - cur);
    }
    let after_start = cur.max(limit_other);
    if end > after_start {
        handle.drop_page_cache_range(after_start, end - after_start);
    }
}

#[allow(clippy::too_many_arguments)]
fn evict_consumed_page_cache(
    handle_a: &BackingReadHandle,
    handle_b: &BackingReadHandle,
    cur_a: u64,
    cur_b: u64,
    consumed: u64,
    next_a: u64,
    next_b: u64,
    limit_a: u64,
    limit_b: u64,
    same_file: bool,
) {
    if consumed == 0 {
        return;
    }
    if !same_file {
        handle_a.drop_page_cache_range(cur_a, consumed);
        handle_b.drop_page_cache_range(cur_b, consumed);
        return;
    }
    evict_same_file_side(handle_a, cur_a, consumed, next_b, limit_b);
    evict_same_file_side(handle_b, cur_b, consumed, next_a, limit_a);
}

fn refresh_live_bounds(
    handle_a: &mut BackingReadHandle,
    handle_b: &mut BackingReadHandle,
    len_a: Option<u64>,
    len_b: Option<u64>,
    state: &mut DiffScanState,
) -> Result<()> {
    handle_a.guard_before_read()?;
    handle_b.guard_before_read()?;
    state.file_size_a = handle_a.file_size();
    state.file_size_b = handle_b.file_size();
    let avail_a = state.file_size_a.saturating_sub(state.start_a);
    let avail_b = state.file_size_b.saturating_sub(state.start_b);
    state.rem_len_a = len_a.map(|l| l.min(avail_a)).unwrap_or(avail_a);
    state.rem_len_b = len_b.map(|l| l.min(avail_b)).unwrap_or(avail_b);
    Ok(())
}

fn clamp_short_read_bounds(
    state: &mut DiffScanState,
    cur_a: u64,
    cur_b: u64,
    got_a: usize,
    got_b: usize,
    step: usize,
    common: usize,
) {
    if got_a < step {
        state.file_size_a = cur_a.saturating_add(got_a as u64);
        state.rem_len_a = state
            .pos
            .saturating_add(got_a.saturating_sub(common) as u64);
    }
    if got_b < step {
        state.file_size_b = cur_b.saturating_add(got_b as u64);
        state.rem_len_b = state
            .pos
            .saturating_add(got_b.saturating_sub(common) as u64);
    }
}

fn decode_chunk_outcome(outcome: ChunkDiffOutcome) -> (u64, Option<DiffStopReason>, bool) {
    match outcome {
        ChunkDiffOutcome::Complete(n) => (n as u64, None, false),
        ChunkDiffOutcome::DiffLimit(n) => (n as u64, Some(DiffStopReason::DiffLimit), false),
        ChunkDiffOutcome::Interrupted { consumed, cancelled } => (
            consumed as u64,
            Some(if cancelled { DiffStopReason::Cancelled } else { DiffStopReason::Budget }),
            true,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn step_diff_chunk(
    handle_a: &mut BackingReadHandle,
    handle_b: &mut BackingReadHandle,
    len_a: Option<u64>,
    len_b: Option<u64>,
    budget: DiffBudget,
    same_file: bool,
    cancel_token: &AtomicBool,
    scratch_a: &mut Vec<u8>,
    scratch_b: &mut Vec<u8>,
    state: &mut DiffScanState,
    on_progress: &mut Option<&mut dyn FnMut(u64, u64)>,
) -> Result<Option<(DiffStopReason, bool)>> {
    refresh_live_bounds(handle_a, handle_b, len_a, len_b, state)?;
    let cmp_len = state.compare_len();
    if state.pos >= cmp_len {
        return Ok(Some((DiffStopReason::Eof, false)));
    }

    let step = (budget.chunk_bytes as u64)
        .min(state.budget_remaining(budget))
        .min(cmp_len.saturating_sub(state.pos))
        .max(1) as usize;
    let cur_a = state.start_a.saturating_add(state.pos);
    let cur_b = state.start_b.saturating_add(state.pos);

    let slice_a = read_side_slice(handle_a, cur_a, step, scratch_a)?;
    let slice_b = read_side_slice(handle_b, cur_b, step, scratch_b)?;
    let (got_a, got_b) = (slice_a.len(), slice_b.len());
    let short_read = got_a < step || got_b < step;
    let common = got_a.min(got_b);

    if common == 0 {
        clamp_short_read_bounds(state, cur_a, cur_b, got_a, got_b, step, 0);
        return Ok(Some((DiffStopReason::Eof, false)));
    }

    let outcome = compare_chunk_bytes(
        &slice_a[..common], &slice_b[..common], cur_a, cur_b,
        budget, cancel_token, state.deadline, &mut state.diffs, &mut state.open_run,
    );
    let (consumed, stop_opt, split_flag) = decode_chunk_outcome(outcome);
    state.pos = state.pos.saturating_add(consumed);
    state.bytes_compared = state.bytes_compared.saturating_add(consumed);
    if let Some(cb) = on_progress.as_deref_mut() {
        cb(state.bytes_compared, cmp_len.max(state.bytes_compared));
    }
    let limit_a = state.start_a.saturating_add(cmp_len);
    let limit_b = state.start_b.saturating_add(cmp_len);
    evict_consumed_page_cache(
        handle_a, handle_b, cur_a, cur_b, consumed,
        state.start_a.saturating_add(state.pos), state.start_b.saturating_add(state.pos),
        limit_a, limit_b, same_file,
    );

    if let Some(reason) = stop_opt {
        if reason == DiffStopReason::DiffLimit && state.pos >= cmp_len {
            return Ok(Some((DiffStopReason::Eof, false)));
        }
        return Ok(Some((reason, split_flag)));
    }
    if short_read {
        clamp_short_read_bounds(state, cur_a, cur_b, got_a, got_b, step, common);
        return Ok(Some((DiffStopReason::Eof, false)));
    }
    if state.pos >= cmp_len {
        return Ok(Some((DiffStopReason::Eof, false)));
    }
    Ok(None)
}

/// Streams a resumable, budget-bounded binary comparison across `[offset_a, offset_a + len_a)`
/// of `handle_a` and `[offset_b, offset_b + len_b)` of `handle_b`.
#[allow(clippy::too_many_arguments)]
pub fn stream_diff_handles(
    handle_a: &mut BackingReadHandle,
    offset_a: u64,
    len_a: Option<u64>,
    handle_b: &mut BackingReadHandle,
    offset_b: u64,
    len_b: Option<u64>,
    budget: DiffBudget,
    cancel_token: &AtomicBool,
    mut on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamDiffResult> {
    handle_a.guard_before_read()?;
    handle_b.guard_before_read()?;

    let budget = sanitize_diff_budget(budget);
    let mut state = DiffScanState::new(handle_a, offset_a, len_a, handle_b, offset_b, len_b, budget);
    if cancel_token.load(Ordering::Relaxed) {
        return Ok(state.finalize(DiffStopReason::Cancelled, false));
    }
    let init_cmp_len = state.compare_len();
    if init_cmp_len == 0 {
        return Ok(state.finalize(DiffStopReason::Eof, false));
    }

    let same_file = handle_a.same_underlying_file(handle_b);
    if same_file && state.start_a == state.start_b {
        state.pos = init_cmp_len;
        state.bytes_compared = init_cmp_len;
        if let Some(cb) = on_progress.as_deref_mut() {
            cb(init_cmp_len, init_cmp_len);
        }
        return Ok(state.finalize(DiffStopReason::Eof, false));
    }
    if budget.max_diffs == 0 {
        return Ok(state.finalize(DiffStopReason::DiffLimit, false));
    }

    let advise_len = match budget.max_scan_bytes {
        0 => init_cmp_len,
        cap => init_cmp_len.min(cap),
    };
    let _madvise = DualMadviseGuard::enter(handle_a, state.start_a, handle_b, state.start_b, advise_len, same_file);
    let mut scratch_a: Vec<u8> = Vec::new();
    let mut scratch_b: Vec<u8> = Vec::new();

    loop {
        if cancel_token.load(Ordering::Relaxed) {
            return Ok(state.finalize(DiffStopReason::Cancelled, true));
        }
        if state.timed_out() || state.budget_remaining(budget) == 0 {
            return Ok(state.finalize(DiffStopReason::Budget, true));
        }
        if let Some((reason, split)) = step_diff_chunk(
            handle_a,
            handle_b,
            len_a,
            len_b,
            budget,
            same_file,
            cancel_token,
            &mut scratch_a,
            &mut scratch_b,
            &mut state,
            &mut on_progress,
        )? {
            return Ok(state.finalize(reason, split));
        }
    }
}
