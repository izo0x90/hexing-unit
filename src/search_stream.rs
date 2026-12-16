//! 2-path directional streaming SIMD search engine directly over [`BackingReadHandle`].
//!
//! - **Path 1 (Direct Slice — `HeapSnapshot` & `Mmap`)**: zero-copy chunk slices directly
//!   over `&[u8]` with upfront `MADV_SEQUENTIAL` (forward only), per-chunk `guard_before_read`
//!   truncation downgrade (`Mmap -> Pread` mid-scan), and `MADV_NORMAL` reset on exit.
//! - **Path 2 (Buffered `PagedPread` Stream)**: single fallible `try_alloc_zeroed_vec` buffer
//!   with page-aligned forward carry overlap, 1-byte lookbehind anchor context, and behind-cursor
//!   Linux `POSIX_FADV_DONTNEED` page-cache eviction.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use regex::bytes::Regex;

use crate::backing::BackingReadHandle;
use crate::config::{
    DEFAULT_MCP_SEARCH_MAX_MATCHES, DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES,
    DEFAULT_MCP_SEARCH_TIMEOUT_MS, DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES,
    SEARCH_CANCEL_CHECK_MASK,
};
use crate::search::{extract_preview, GrepMatch, ParsedSearchQuery, QueryMode};
use crate::{os_io, Error, Result};

/// Scan direction for resumable streaming search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchDirection {
    #[default]
    Forward,
    Backward,
}

impl SearchDirection {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "forward" | "fwd" => Some(Self::Forward),
            "backward" | "back" | "bwd" => Some(Self::Backward),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forward => "forward",
            Self::Backward => "backward",
        }
    }
}

/// Terminal reason explaining why a [`StreamSearchResult`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchStopReason {
    Eof,
    Bof,
    MatchLimit,
    Budget,
    Cancelled,
}

impl SearchStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Eof => "eof",
            Self::Bof => "bof",
            Self::MatchLimit => "match_limit",
            Self::Budget => "budget",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Resource & slicing budget controlling a single [`stream_search`] invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchBudget {
    pub max_matches: usize,
    pub max_scan_bytes: u64,
    pub timeout_ms: u64,
    pub chunk_bytes: usize,
    pub overlap_bytes: usize,
    pub include_preview: bool,
}

impl Default for SearchBudget {
    fn default() -> Self {
        Self {
            max_matches: DEFAULT_MCP_SEARCH_MAX_MATCHES,
            max_scan_bytes: DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES,
            timeout_ms: DEFAULT_MCP_SEARCH_TIMEOUT_MS,
            chunk_bytes: DEFAULT_STREAM_CHUNK_BYTES,
            overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
            include_preview: true,
        }
    }
}

/// Resumable result returned by [`stream_search`] and serialized into TOON v4.4 by MCP `search`.
#[derive(Debug, Clone)]
pub struct StreamSearchResult {
    pub matches: Vec<GrepMatch>,
    pub start_offset: u64,
    pub scanned_from: u64,
    pub scanned_to: u64,
    pub next_offset: Option<u64>,
    pub stop_reason: SearchStopReason,
    pub done: bool,
    pub bytes_scanned: u64,
    pub file_size: u64,
    pub direction: SearchDirection,
}

#[derive(Default)]
struct ChunkScanOutcome {
    matches: Vec<GrepMatch>,
    limit_hit: bool,
    cancelled: bool,
    timed_out: bool,
    last_match_range: Option<(u64, u64)>,
}

struct ScanState {
    matches: Vec<GrepMatch>,
    cursor: u64,
    scanned_from: u64,
    scanned_to: u64,
    bytes_scanned: u64,
    effective_file_len: u64,
    deadline: Option<Instant>,
}

impl ScanState {
    fn new(start: u64, file_len: u64, budget: SearchBudget) -> Self {
        let deadline = if budget.timeout_ms > 0 {
            Some(Instant::now() + Duration::from_millis(budget.timeout_ms))
        } else {
            None
        };
        Self {
            matches: Vec::new(),
            cursor: start,
            scanned_from: start,
            scanned_to: start,
            bytes_scanned: 0,
            effective_file_len: file_len,
            deadline,
        }
    }

    #[inline]
    fn remaining_matches(&self, budget: SearchBudget) -> usize {
        budget.max_matches.saturating_sub(self.matches.len())
    }

    #[inline]
    fn timed_out(&self) -> bool {
        self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    #[inline]
    fn bytes_remaining_in_budget(&self, budget: SearchBudget) -> u64 {
        if budget.max_scan_bytes == 0 {
            u64::MAX
        } else {
            budget.max_scan_bytes.saturating_sub(self.bytes_scanned)
        }
    }
}

struct ScanContext<'a, 'cb> {
    file_path: &'a Path,
    regex: &'a Regex,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &'a AtomicBool,
    on_progress: Option<&'a mut (dyn FnMut(u64, u64) + 'cb)>,
}

impl<'a, 'cb> ScanContext<'a, 'cb> {
    fn emit_progress(&mut self, state: &ScanState, total_bytes: u64) {
        if let Some(cb) = self.on_progress.as_deref_mut() {
            cb(state.bytes_scanned, total_bytes);
        }
    }

    fn scan_chunk(
        &self,
        haystack: &[u8],
        haystack_abs_offset: u64,
        accept_min: u64,
        accept_max: u64,
        state: &ScanState,
    ) -> ChunkScanOutcome {
        let remaining_limit = state.remaining_matches(self.budget);
        if haystack.is_empty() || remaining_limit == 0 || accept_min >= accept_max {
            return ChunkScanOutcome::default();
        }
        let start_local = accept_min.saturating_sub(haystack_abs_offset) as usize;
        let accept_end_local = accept_max
            .saturating_sub(haystack_abs_offset)
            .min(haystack.len() as u64) as usize;
        let (raw_pairs, limit_hit, cancelled, timed_out) = collect_chunk_pairs(
            self.regex,
            haystack,
            start_local,
            accept_end_local,
            self.direction,
            remaining_limit,
            self.cancel_token,
            state.deadline,
        );
        if (cancelled || timed_out) && self.direction == SearchDirection::Backward {
            return ChunkScanOutcome { cancelled, timed_out, ..ChunkScanOutcome::default() };
        }
        let last_match_range = raw_pairs.last().map(|&(s, e)| {
            (
                haystack_abs_offset.saturating_add(s as u64),
                haystack_abs_offset.saturating_add(e as u64),
            )
        });
        let matches = materialize_chunk_matches(
            self.file_path,
            haystack,
            haystack_abs_offset,
            &raw_pairs,
            self.budget.include_preview,
        );
        ChunkScanOutcome { matches, limit_hit, cancelled, timed_out, last_match_range }
    }
}

#[inline]
fn check_chunk_interrupt(
    seen: usize,
    cancel_token: &AtomicBool,
    deadline: Option<Instant>,
) -> (bool, bool) {
    if (seen & SEARCH_CANCEL_CHECK_MASK) != 0 {
        return (false, false);
    }
    if cancel_token.load(Ordering::Relaxed) {
        return (true, false);
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return (false, true);
    }
    (false, false)
}

fn collect_chunk_pairs(
    regex: &Regex,
    haystack: &[u8],
    start_local: usize,
    accept_end_local: usize,
    direction: SearchDirection,
    remaining_limit: usize,
    cancel_token: &AtomicBool,
    deadline: Option<Instant>,
) -> (Vec<(usize, usize)>, bool, bool, bool) {
    let mut pos = start_local;
    let mut fwd_offsets: Vec<(usize, usize)> = Vec::new();
    let mut bwd_ring: VecDeque<(usize, usize)> = VecDeque::new();
    let (mut limit_hit, mut cancelled, mut timed_out) = (false, false, false);
    let mut seen: usize = 0;

    while pos <= haystack.len() && pos < accept_end_local {
        let (c, t) = check_chunk_interrupt(seen, cancel_token, deadline);
        if c || t {
            cancelled = c;
            timed_out = t;
            break;
        }
        let Some(m) = regex.find_at(haystack, pos) else {
            break;
        };
        seen = seen.saturating_add(1);
        let (m_start, m_end) = (m.start(), m.end());
        if m_start >= accept_end_local {
            break;
        }
        match direction {
            SearchDirection::Forward => {
                fwd_offsets.push((m_start, m_end));
                if fwd_offsets.len() >= remaining_limit {
                    limit_hit = true;
                    break;
                }
            }
            SearchDirection::Backward => {
                if bwd_ring.len() == remaining_limit {
                    bwd_ring.pop_front();
                    limit_hit = true;
                }
                bwd_ring.push_back((m_start, m_end));
            }
        }
        pos = if m_end > m_start { m_end } else { m_end.saturating_add(1) };
    }
    let pairs = match direction {
        SearchDirection::Forward => fwd_offsets,
        SearchDirection::Backward => bwd_ring.into_iter().collect(),
    };
    (pairs, limit_hit, cancelled, timed_out)
}

fn materialize_chunk_matches(
    file_path: &Path,
    haystack: &[u8],
    haystack_abs_offset: u64,
    raw_pairs: &[(usize, usize)],
    include_preview: bool,
) -> Vec<GrepMatch> {
    let mut matches = Vec::with_capacity(raw_pairs.len());
    for &(s, e) in raw_pairs {
        let (path, preview) = if include_preview {
            (file_path.to_path_buf(), extract_preview(haystack, s as u64, e as u64))
        } else {
            (PathBuf::new(), String::new())
        };
        matches.push(GrepMatch {
            file_path: path,
            start: haystack_abs_offset.saturating_add(s as u64),
            end: haystack_abs_offset.saturating_add(e as u64),
            preview,
        });
    }
    matches
}

fn empty_result(
    direction: SearchDirection,
    start: u64,
    file_len: u64,
    stop_reason: SearchStopReason,
) -> StreamSearchResult {
    let done = matches!(stop_reason, SearchStopReason::Eof | SearchStopReason::Bof);
    StreamSearchResult {
        matches: Vec::new(),
        start_offset: start,
        scanned_from: start,
        scanned_to: start,
        next_offset: if done { None } else { Some(start) },
        stop_reason,
        done,
        bytes_scanned: 0,
        file_size: file_len,
        direction,
    }
}

fn finalize_forward(state: ScanState, stop: SearchStopReason) -> StreamSearchResult {
    let file_len = state.effective_file_len;
    let cursor = state.cursor.min(file_len);
    let done = stop == SearchStopReason::Eof || cursor >= file_len;
    let final_stop = if done && stop != SearchStopReason::Cancelled {
        SearchStopReason::Eof
    } else {
        stop
    };
    StreamSearchResult {
        matches: state.matches,
        start_offset: state.scanned_from.min(file_len),
        scanned_from: state.scanned_from.min(file_len),
        scanned_to: if final_stop == SearchStopReason::Eof { file_len } else { cursor },
        next_offset: if done { None } else { Some(cursor) },
        stop_reason: final_stop,
        done,
        bytes_scanned: state.bytes_scanned,
        file_size: file_len,
        direction: SearchDirection::Forward,
    }
}

fn finalize_backward(mut state: ScanState, stop: SearchStopReason) -> StreamSearchResult {
    let file_len = state.effective_file_len;
    state.matches.sort_by_key(|m| m.start);
    let start_clamped = state.scanned_to.min(file_len);
    let (scanned_from, final_stop, done) = if stop == SearchStopReason::MatchLimit {
        let lowest = state.matches.first().map(|m| m.start).unwrap_or(state.cursor);
        let done = lowest == 0;
        (lowest, if done { SearchStopReason::Bof } else { stop }, done)
    } else {
        let cursor = state.cursor.min(file_len);
        let done = stop == SearchStopReason::Bof || cursor == 0;
        let fstop = if done && stop != SearchStopReason::Cancelled {
            SearchStopReason::Bof
        } else {
            stop
        };
        (if fstop == SearchStopReason::Bof { 0 } else { cursor }, fstop, done)
    };
    StreamSearchResult {
        matches: state.matches,
        start_offset: start_clamped,
        scanned_from,
        scanned_to: start_clamped,
        next_offset: if done { None } else { Some(scanned_from) },
        stop_reason: final_stop,
        done,
        bytes_scanned: state.bytes_scanned,
        file_size: file_len,
        direction: SearchDirection::Backward,
    }
}

fn finalize_state(
    direction: SearchDirection,
    state: ScanState,
    stop: SearchStopReason,
) -> StreamSearchResult {
    match direction {
        SearchDirection::Forward => finalize_forward(state, stop),
        SearchDirection::Backward => finalize_backward(state, stop),
    }
}

fn compute_forward_bounds(
    cursor: u64,
    file_len: u64,
    rem: u64,
    budget: SearchBudget,
) -> (u64, u64) {
    let step_cap = (budget.chunk_bytes as u64).min(rem).max(1);
    let accept_end = cursor.saturating_add(step_cap).min(file_len);
    let read_end = if accept_end >= file_len {
        file_len
    } else {
        accept_end.saturating_add(budget.overlap_bytes as u64).min(file_len)
    };
    (accept_end, read_end)
}

fn compute_backward_bounds(
    cursor: u64,
    file_len: u64,
    rem: u64,
    budget: SearchBudget,
) -> (u64, u64) {
    let step = (budget.chunk_bytes as u64).min(rem).min(cursor).max(1);
    let chunk_start = cursor.saturating_sub(step);
    let read_end = if cursor >= file_len {
        file_len
    } else {
        cursor.saturating_add(budget.overlap_bytes as u64).min(file_len)
    };
    (chunk_start, read_end)
}

fn sanitize_budget(mut budget: SearchBudget) -> SearchBudget {
    if budget.chunk_bytes == 0 {
        budget.chunk_bytes = DEFAULT_STREAM_CHUNK_BYTES;
    }
    if budget.overlap_bytes >= budget.chunk_bytes {
        budget.overlap_bytes = budget.chunk_bytes / 2;
    }
    budget
}

/// Streams a directional, budget-bounded SIMD search over any [`BackingReadHandle`].
pub fn stream_search(
    handle: &mut BackingReadHandle,
    file_path: &Path,
    query_str: &str,
    start_offset: u64,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &AtomicBool,
    on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamSearchResult> {
    stream_search_with_mode(
        handle,
        file_path,
        query_str,
        QueryMode::Auto,
        start_offset,
        direction,
        budget,
        cancel_token,
        on_progress,
    )
}

/// Streams a directional, budget-bounded SIMD search with explicit [`QueryMode`]
/// (`Auto`, `Text`, or `Hex`).
pub fn stream_search_with_mode(
    local_handle: &mut BackingReadHandle,
    file_path: &Path,
    query_str: &str,
    query_mode: QueryMode,
    start_offset: u64,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &AtomicBool,
    on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamSearchResult> {
    let parsed = ParsedSearchQuery::parse_with_mode(query_str, query_mode)?;
    local_handle.guard_before_read()?;
    let file_len = local_handle.file_size();
    let clamped_start = start_offset.min(file_len);
    let end_stop = match direction {
        SearchDirection::Forward => SearchStopReason::Eof,
        SearchDirection::Backward => SearchStopReason::Bof,
    };

    let Some(regex) = parsed.regex else {
        return Ok(empty_result(direction, clamped_start, file_len, end_stop));
    };
    if cancel_token.load(Ordering::Relaxed) {
        return Ok(empty_result(direction, clamped_start, file_len, SearchStopReason::Cancelled));
    }
    if file_len == 0
        || (direction == SearchDirection::Forward && clamped_start >= file_len)
        || (direction == SearchDirection::Backward && clamped_start == 0)
    {
        return Ok(empty_result(direction, clamped_start, file_len, end_stop));
    }

    let budget = sanitize_budget(budget);
    if budget.max_matches == 0 {
        return Ok(empty_result(direction, clamped_start, file_len, SearchStopReason::MatchLimit));
    }

    let mut state = ScanState::new(clamped_start, file_len, budget);
    let mut ctx = ScanContext {
        file_path,
        regex: &regex,
        direction,
        budget,
        cancel_token,
        on_progress,
    };

    let stop = execute_search_paths(local_handle, &mut ctx, &mut state, clamped_start, file_len)?;
    Ok(finalize_state(direction, state, stop))
}

fn execute_search_paths(
    handle: &mut BackingReadHandle,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    clamped_start: u64,
    file_len: u64,
) -> Result<SearchStopReason> {
    if handle.borrow_direct_slice().is_some() {
        let advised_len = if ctx.direction == SearchDirection::Forward {
            let len = file_len.saturating_sub(clamped_start);
            handle.advise_sequential_range(clamped_start, len);
            len
        } else {
            0
        };
        let direct_res = scan_direct_slice_path(handle, ctx, state);
        if advised_len > 0 {
            handle.advise_normal_range(clamped_start, advised_len);
        }
        if let Some(stop) = direct_res? {
            return Ok(stop);
        }
    }
    scan_pread_stream_path(handle, ctx, state)
}

fn scan_direct_slice_path(
    handle: &mut BackingReadHandle,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<Option<SearchStopReason>> {
    loop {
        if ctx.cancel_token.load(Ordering::Relaxed) {
            return Ok(Some(SearchStopReason::Cancelled));
        }
        if state.timed_out() {
            return Ok(Some(SearchStopReason::Budget));
        }
        handle.guard_before_read()?;
        let Some(full_slice) = handle.borrow_direct_slice() else {
            state.effective_file_len = handle.file_size();
            return Ok(None);
        };
        let file_len = full_slice.len() as u64;
        state.effective_file_len = file_len;

        let stop = match ctx.direction {
            SearchDirection::Forward => step_direct_forward(full_slice, file_len, ctx, state),
            SearchDirection::Backward => step_direct_backward(full_slice, file_len, ctx, state),
        };
        if let Some(reason) = stop {
            return Ok(Some(reason));
        }
    }
}

fn step_direct_forward(
    full_slice: &[u8],
    file_len: u64,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    if state.cursor >= file_len {
        return Some(SearchStopReason::Eof);
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Some(SearchStopReason::Budget);
    }
    let (accept_end, read_end) = compute_forward_bounds(state.cursor, file_len, rem, ctx.budget);
    let ctx_start = state.cursor.saturating_sub(1);
    let haystack = &full_slice[ctx_start as usize..read_end as usize];
    let outcome = ctx.scan_chunk(haystack, ctx_start, state.cursor, accept_end, state);
    apply_forward_outcome(ctx, state, accept_end, file_len, outcome)
}

fn step_direct_backward(
    full_slice: &[u8],
    file_len: u64,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    if state.cursor == 0 {
        return Some(SearchStopReason::Bof);
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Some(SearchStopReason::Budget);
    }
    let (chunk_start, read_end) = compute_backward_bounds(state.cursor, file_len, rem, ctx.budget);
    let ctx_start = chunk_start.saturating_sub(1);
    let haystack = &full_slice[ctx_start as usize..read_end as usize];
    let outcome = ctx.scan_chunk(haystack, ctx_start, chunk_start, state.cursor, state);
    apply_backward_outcome(ctx, state, chunk_start, file_len, outcome)
}

fn advance_forward_state(state: &mut ScanState, old_cursor: u64, next_cursor: u64) {
    state.bytes_scanned = state
        .bytes_scanned
        .saturating_add(next_cursor.saturating_sub(old_cursor));
    state.cursor = next_cursor;
    state.scanned_to = next_cursor;
}

fn resume_offset_after_partial_forward(
    last_match: Option<(u64, u64)>,
    fallback: u64,
    old_cursor: u64,
    file_len: u64,
) -> u64 {
    match last_match {
        Some((s, e)) if s == e => e.saturating_add(1).min(file_len),
        Some((_, e)) => e.max(old_cursor).min(file_len),
        None => fallback.min(file_len),
    }
}

fn apply_forward_outcome(
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    accept_end: u64,
    file_len: u64,
    outcome: ChunkScanOutcome,
) -> Option<SearchStopReason> {
    let old_cursor = state.cursor;
    state.matches.extend(outcome.matches);

    if outcome.cancelled || outcome.timed_out {
        let adv = resume_offset_after_partial_forward(
            outcome.last_match_range,
            old_cursor,
            old_cursor,
            file_len,
        );
        advance_forward_state(state, old_cursor, adv);
        ctx.emit_progress(state, file_len);
        return Some(if outcome.cancelled {
            SearchStopReason::Cancelled
        } else {
            SearchStopReason::Budget
        });
    }

    if outcome.limit_hit || state.matches.len() >= ctx.budget.max_matches {
        let adv = resume_offset_after_partial_forward(
            outcome.last_match_range,
            accept_end,
            old_cursor,
            file_len,
        );
        advance_forward_state(state, old_cursor, adv);
        ctx.emit_progress(state, file_len);
        return Some(SearchStopReason::MatchLimit);
    }

    let next_cursor = match outcome.last_match_range {
        Some((_, e)) => accept_end.max(e).min(file_len),
        None => accept_end.min(file_len),
    };
    advance_forward_state(state, old_cursor, next_cursor);
    ctx.emit_progress(state, file_len);

    if state.cursor >= file_len {
        return Some(SearchStopReason::Eof);
    }
    if state.bytes_remaining_in_budget(ctx.budget) == 0 || state.timed_out() {
        return Some(SearchStopReason::Budget);
    }
    None
}

fn apply_backward_outcome(
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    chunk_start: u64,
    file_len: u64,
    outcome: ChunkScanOutcome,
) -> Option<SearchStopReason> {
    if outcome.cancelled || outcome.timed_out {
        ctx.emit_progress(state, file_len);
        return Some(if outcome.cancelled {
            SearchStopReason::Cancelled
        } else {
            SearchStopReason::Budget
        });
    }

    let old_cursor = state.cursor;
    state.matches.extend(outcome.matches);
    state.bytes_scanned = state
        .bytes_scanned
        .saturating_add(old_cursor.saturating_sub(chunk_start));
    state.cursor = chunk_start;
    state.scanned_from = state.scanned_from.min(chunk_start);
    ctx.emit_progress(state, file_len);

    if outcome.limit_hit || state.matches.len() >= ctx.budget.max_matches {
        return Some(SearchStopReason::MatchLimit);
    }
    if state.cursor == 0 {
        return Some(SearchStopReason::Bof);
    }
    if state.bytes_remaining_in_budget(ctx.budget) == 0 || state.timed_out() {
        return Some(SearchStopReason::Budget);
    }
    None
}

/// Reusable single-buffer forward carry window for Path 2 (`PagedPread`).
/// Keeps `pread` reads aligned when `chunk_bytes >= page_size()`.
struct CarryWindow {
    buf: Vec<u8>,
    file_start: u64,
    valid_len: usize,
    eff_overlap: usize,
}

impl CarryWindow {
    fn new(buf: Vec<u8>, eff_overlap: usize) -> Self {
        Self { buf, file_start: 0, valid_len: 0, eff_overlap }
    }

    fn fill_range(
        &mut self,
        handle: &BackingReadHandle,
        want_start: u64,
        want_end: u64,
    ) -> Result<(usize, bool)> {
        let want_len = (want_end.saturating_sub(want_start) as usize).min(self.buf.len());
        let old_end = self.file_start.saturating_add(self.valid_len as u64);

        let reuse = if self.valid_len > 0 && want_start >= self.file_start && want_start < old_end
        {
            let rel = (want_start - self.file_start) as usize;
            let avail = self.valid_len.saturating_sub(rel).min(want_len);
            if rel > 0 && avail > 0 {
                self.buf.copy_within(rel..rel + avail, 0);
            }
            avail
        } else {
            0
        };

        let fresh_start = want_start.saturating_add(reuse as u64);
        let fresh_want = want_len.saturating_sub(reuse);
        let fresh_read = if fresh_want > 0 {
            handle.read_at(fresh_start, &mut self.buf[reuse..reuse + fresh_want])?
        } else {
            0
        };

        self.file_start = want_start;
        self.valid_len = reuse + fresh_read;
        Ok((self.valid_len, fresh_read < fresh_want))
    }
}

fn scan_pread_stream_path(
    handle: &mut BackingReadHandle,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<SearchStopReason> {
    let file_len = handle.file_size();
    state.effective_file_len = file_len;

    if ctx.direction == SearchDirection::Forward {
        handle.advise_sequential_range(state.cursor, file_len.saturating_sub(state.cursor));
    }

    let max_step = if ctx.budget.max_scan_bytes > 0 {
        (ctx.budget.chunk_bytes as u64)
            .min(ctx.budget.max_scan_bytes)
            .min(file_len) as usize
    } else {
        (ctx.budget.chunk_bytes as u64).min(file_len) as usize
    };
    let page = os_io::page_size();
    let eff_overlap = if max_step >= page && ctx.budget.overlap_bytes > 0 {
        ctx.budget.overlap_bytes.div_ceil(page).saturating_mul(page)
    } else {
        ctx.budget.overlap_bytes
    };
    let buf_cap = max_step
        .saturating_add(eff_overlap)
        .saturating_add(1)
        .min((file_len.min(usize::MAX as u64) as usize).max(1))
        .max(1);
    let mut carry = CarryWindow::new(os_io::try_alloc_zeroed_vec(buf_cap)?, eff_overlap);

    loop {
        if ctx.cancel_token.load(Ordering::Relaxed) {
            return Ok(SearchStopReason::Cancelled);
        }
        if state.timed_out() {
            return Ok(SearchStopReason::Budget);
        }
        let stop = match ctx.direction {
            SearchDirection::Forward => step_pread_forward(handle, &mut carry, ctx, state)?,
            SearchDirection::Backward => step_pread_backward(handle, &mut carry, ctx, state)?,
        };
        if let Some(reason) = stop {
            return Ok(reason);
        }
    }
}

fn compute_pread_forward_window(
    old_cursor: u64,
    file_len: u64,
    rem: u64,
    carry: &CarryWindow,
    budget: SearchBudget,
) -> (u64, u64, u64) {
    let ctx_start = old_cursor.saturating_sub(1);
    let max_body = carry.buf.len().saturating_sub((old_cursor - ctx_start) as usize);
    let step_cap = (budget.chunk_bytes as u64).min(rem).min(max_body as u64).max(1);
    let accept_end = old_cursor.saturating_add(step_cap).min(file_len);
    let max_read_end = ctx_start.saturating_add(carry.buf.len() as u64);
    let read_end = if accept_end >= file_len {
        file_len
    } else {
        accept_end.saturating_add(carry.eff_overlap as u64).min(file_len).min(max_read_end)
    };
    (ctx_start, accept_end, read_end)
}

fn handle_backward_truncation(
    handle: &mut BackingReadHandle,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    let new_len = handle.refresh_file_size().unwrap_or(0);
    state.effective_file_len = new_len;
    if new_len < state.cursor {
        state.cursor = new_len;
        if state.bytes_scanned == 0 {
            state.scanned_from = new_len;
            state.scanned_to = new_len;
        }
        if new_len == 0 {
            return Some(SearchStopReason::Bof);
        }
        return None;
    }
    Some(SearchStopReason::Bof)
}

fn step_pread_forward(
    handle: &BackingReadHandle,
    carry: &mut CarryWindow,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<Option<SearchStopReason>> {
    let file_len = state.effective_file_len;
    if state.cursor >= file_len {
        return Ok(Some(SearchStopReason::Eof));
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Ok(Some(SearchStopReason::Budget));
    }

    let old_cursor = state.cursor;
    let (ctx_start, accept_end, read_end) =
        compute_pread_forward_window(old_cursor, file_len, rem, carry, ctx.budget);

    let (valid_len, short_read) = carry.fill_range(handle, ctx_start, read_end)?;
    let actual_end = ctx_start.saturating_add(valid_len as u64);
    if valid_len == 0 || actual_end <= old_cursor {
        state.effective_file_len = actual_end;
        return Ok(Some(SearchStopReason::Eof));
    }

    let eff_file_len = if short_read {
        state.effective_file_len = actual_end;
        actual_end
    } else {
        file_len
    };
    let eff_accept = if short_read { actual_end } else { accept_end.min(actual_end) };

    let outcome = ctx.scan_chunk(&carry.buf[..valid_len], ctx_start, old_cursor, eff_accept, state);
    let stop = apply_forward_outcome(ctx, state, eff_accept, eff_file_len, outcome);
    if state.cursor > old_cursor {
        handle.drop_page_cache_range(old_cursor, state.cursor.saturating_sub(old_cursor));
    }
    Ok(stop)
}

fn step_pread_backward(
    handle: &mut BackingReadHandle,
    carry: &mut CarryWindow,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<Option<SearchStopReason>> {
    let file_len = state.effective_file_len;
    if state.cursor == 0 {
        return Ok(Some(SearchStopReason::Bof));
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Ok(Some(SearchStopReason::Budget));
    }

    let old_cursor = state.cursor;
    let max_step = carry
        .buf
        .len()
        .saturating_sub(ctx.budget.overlap_bytes)
        .saturating_sub(1)
        .max(1) as u64;
    let step = (ctx.budget.chunk_bytes as u64)
        .min(rem)
        .min(old_cursor)
        .min(max_step)
        .max(1);
    let chunk_start = old_cursor.saturating_sub(step);
    let ctx_start = chunk_start.saturating_sub(1);
    let read_end = if old_cursor >= file_len {
        file_len
    } else {
        old_cursor
            .saturating_add(ctx.budget.overlap_bytes as u64)
            .min(file_len)
    };
    let want_len = (read_end.saturating_sub(ctx_start) as usize).min(carry.buf.len());
    let valid_len = handle.read_at(ctx_start, &mut carry.buf[..want_len])?;

    if valid_len == 0 {
        return Ok(handle_backward_truncation(handle, state));
    }

    let eff_accept_max = old_cursor.min(ctx_start.saturating_add(valid_len as u64));
    let outcome =
        ctx.scan_chunk(&carry.buf[..valid_len], ctx_start, chunk_start, eff_accept_max, state);
    let stop = apply_backward_outcome(ctx, state, chunk_start, file_len, outcome);
    handle.drop_page_cache_range(chunk_start, old_cursor.saturating_sub(chunk_start));
    Ok(stop)
}

/// Convenience formatter extracting `(start, end)` match offset pairs for testing/debugging.
pub fn format_stream_match_offsets(result: &StreamSearchResult) -> Vec<(u64, u64)> {
    result.matches.iter().map(|m| (m.start, m.end)).collect()
}

/// Bidirectional TUI wrapper running forward and backward streaming scans around `cursor_offset`.
pub fn stream_search_bidirectional(
    handle: &BackingReadHandle,
    file_path: &Path,
    query_str: &str,
    cursor_offset: u64,
    target_per_direction: usize,
    chunk_bytes: usize,
    cancel_token: &AtomicBool,
) -> Result<(StreamSearchResult, StreamSearchResult)> {
    let budget = SearchBudget {
        max_matches: target_per_direction.max(1),
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: if chunk_bytes == 0 {
            DEFAULT_STREAM_CHUNK_BYTES
        } else {
            chunk_bytes
        },
        overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
        include_preview: true,
    };

    let mut shared_handle = handle.clone();
    let fwd = stream_search_with_mode(
        &mut shared_handle,
        file_path,
        query_str,
        QueryMode::Auto,
        cursor_offset,
        SearchDirection::Forward,
        budget,
        cancel_token,
        None,
    )?;
    if fwd.stop_reason == SearchStopReason::Cancelled {
        return Err(Error::RegexError("Cancelled".to_string()));
    }
    let bwd = stream_search_with_mode(
        &mut shared_handle,
        file_path,
        query_str,
        QueryMode::Auto,
        cursor_offset,
        SearchDirection::Backward,
        budget,
        cancel_token,
        None,
    )?;
    if bwd.stop_reason == SearchStopReason::Cancelled {
        return Err(Error::RegexError("Cancelled".to_string()));
    }
    Ok((fwd, bwd))
}
