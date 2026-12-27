//! 2-path directional streaming SIMD search engine directly over [`BackingReadHandle`].
//!
//! - **Path 1 (Direct Slice — `HeapSnapshot` & `Mmap`)**: zero-copy chunk slices directly
//!   over `&[u8]` with upfront `MADV_SEQUENTIAL` (forward only), per-chunk `guard_before_read`
//!   truncation downgrade (`Mmap -> Pread` mid-scan), and `MADV_NORMAL` reset on exit.
//! - **Path 2 (Buffered `PagedPread` Stream)**: single fallible `try_resize_zeroed_vec` buffer
//!   (reusable across slots via [`SearchScratch`]) with page-aligned forward carry overlap,
//!   1-byte lookbehind anchor context, and behind-cursor Linux `POSIX_FADV_DONTNEED` eviction.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::hex_pattern::{CompiledSearchMatcher, MatchStep};

use crate::backing::BackingReadHandle;
use crate::config::{
    DEFAULT_MCP_SEARCH_MAX_MATCHES, DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES,
    DEFAULT_MCP_SEARCH_TIMEOUT_MS, DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES,
    MAX_STREAM_CHUNK_BYTES, SEARCH_CANCEL_CHECK_MASK,
};
use crate::search::{extract_preview, GrepMatch, ParsedSearchQuery, QueryMode, SearchQueryOptions};
use crate::search_stream_pread::scan_pread_stream_path;
use crate::{os_io, Error, Result};

/// Reusable OOM-safe scratch buffer for Path 2 (`PagedPread`) streaming scans across slots.
///
/// Allocated lazily only when a `PagedPread` (or downgraded `Mmap`) slot is actually scanned.
pub(crate) struct SearchScratch {
    buf: Vec<u8>,
}

impl SearchScratch {
    pub(crate) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub(crate) fn acquire_slice(&mut self, len: usize) -> Result<&mut [u8]> {
        os_io::try_resize_zeroed_vec(&mut self.buf, len)?;
        Ok(&mut self.buf[..len])
    }
}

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
    pub is_hex: bool,
}

#[derive(Default)]
pub(crate) struct ChunkScanOutcome {
    matches: Vec<GrepMatch>,
    limit_hit: bool,
    cancelled: bool,
    timed_out: bool,
    last_match_range: Option<(u64, u64)>,
}

pub(crate) struct ScanState {
    matches: Vec<GrepMatch>,
    pub(crate) cursor: u64,
    pub(crate) scanned_from: u64,
    pub(crate) scanned_to: u64,
    pub(crate) bytes_scanned: u64,
    pub(crate) effective_file_len: u64,
    pub(crate) range_min: u64,
    pub(crate) range_max: u64,
    pub(crate) bwd_read_cap: Option<u64>,
    deadline: Option<Instant>,
}

impl ScanState {
    fn new(
        start: u64,
        file_len: u64,
        range_min: u64,
        range_max: u64,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            matches: Vec::new(),
            cursor: start,
            scanned_from: start,
            scanned_to: start,
            bytes_scanned: 0,
            effective_file_len: file_len,
            range_min,
            range_max,
            bwd_read_cap: None,
            deadline,
        }
    }

    #[inline]
    pub(crate) fn eff_end(&self) -> u64 {
        self.effective_file_len.min(self.range_max)
    }

    #[inline]
    pub(crate) fn eff_min(&self) -> u64 {
        self.range_min.min(self.effective_file_len)
    }

    #[inline]
    fn remaining_matches(&self, budget: SearchBudget) -> usize {
        budget.max_matches.saturating_sub(self.matches.len())
    }

    #[inline]
    pub(crate) fn timed_out(&self) -> bool {
        self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    #[inline]
    pub(crate) fn bytes_remaining_in_budget(&self, budget: SearchBudget) -> u64 {
        if budget.max_scan_bytes == 0 {
            u64::MAX
        } else {
            budget.max_scan_bytes.saturating_sub(self.bytes_scanned)
        }
    }
}

pub(crate) struct ScanContext<'a, 'cb> {
    file_path: &'a Path,
    matcher: &'a CompiledSearchMatcher,
    pub(crate) direction: SearchDirection,
    pub(crate) budget: SearchBudget,
    pub(crate) cancel_token: &'a AtomicBool,
    on_progress: Option<&'a mut (dyn FnMut(u64, u64) + 'cb)>,
}

impl<'a, 'cb> ScanContext<'a, 'cb> {
    fn emit_progress(&mut self, state: &ScanState) {
        if let Some(cb) = self.on_progress.as_deref_mut() {
            let target_span = match self.direction {
                SearchDirection::Forward => state.eff_end().saturating_sub(state.scanned_from),
                SearchDirection::Backward => state.scanned_to.saturating_sub(state.eff_min()),
            };
            cb(state.bytes_scanned, target_span.max(state.bytes_scanned));
        }
    }

    pub(crate) fn scan_chunk(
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
            self.matcher,
            haystack,
            start_local,
            accept_end_local,
            self.direction,
            remaining_limit,
            self.cancel_token,
            state.deadline,
        );
        if (cancelled || timed_out) && self.direction == SearchDirection::Backward {
            return ChunkScanOutcome {
                cancelled,
                timed_out,
                ..ChunkScanOutcome::default()
            };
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
        ChunkScanOutcome {
            matches,
            limit_hit,
            cancelled,
            timed_out,
            last_match_range,
        }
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

#[allow(clippy::too_many_arguments)]
fn collect_chunk_pairs(
    matcher: &CompiledSearchMatcher,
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
        let (m_start, m_end) = match matcher.find_in_range(
            haystack,
            pos,
            accept_end_local,
            cancel_token,
            deadline,
        ) {
            MatchStep::Found(s, e) => (s, e),
            MatchStep::None => break,
            MatchStep::Cancelled => {
                cancelled = true;
                break;
            }
            MatchStep::TimedOut => {
                timed_out = true;
                break;
            }
        };
        seen = seen.saturating_add(1);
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
        pos = if m_end > m_start {
            m_end
        } else {
            m_end.saturating_add(1)
        };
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
            (
                file_path.to_path_buf(),
                extract_preview(haystack, s as u64, e as u64),
            )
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
    is_hex: bool,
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
        is_hex,
    }
}

fn finalize_forward(
    state: ScanState,
    stop: SearchStopReason,
    is_hex: bool,
) -> StreamSearchResult {
    let file_len = state.effective_file_len;
    let eff_end = state.eff_end();
    let cursor = state.cursor.min(eff_end);
    let done = stop == SearchStopReason::Eof || cursor >= eff_end;
    let final_stop = if done && stop != SearchStopReason::Cancelled {
        SearchStopReason::Eof
    } else {
        stop
    };
    let scanned_to = if final_stop == SearchStopReason::Eof {
        eff_end
    } else {
        cursor
    };
    let scanned_from = state.scanned_from.min(scanned_to);
    StreamSearchResult {
        matches: state.matches,
        start_offset: scanned_from,
        scanned_from,
        scanned_to,
        next_offset: if done { None } else { Some(cursor) },
        stop_reason: final_stop,
        done,
        bytes_scanned: state.bytes_scanned,
        file_size: file_len,
        direction: SearchDirection::Forward,
        is_hex,
    }
}

fn finalize_backward(
    mut state: ScanState,
    stop: SearchStopReason,
    is_hex: bool,
) -> StreamSearchResult {
    let file_len = state.effective_file_len;
    let eff_min = state.eff_min();
    state.matches.sort_by_key(|m| m.start);
    let start_clamped = state.scanned_to.min(file_len);
    let (scanned_from, final_stop, done) = if stop == SearchStopReason::MatchLimit {
        let lowest = state
            .matches
            .first()
            .map(|m| m.start)
            .unwrap_or(state.cursor)
            .max(eff_min);
        let done = lowest <= eff_min;
        (
            lowest.min(start_clamped),
            if done { SearchStopReason::Bof } else { stop },
            done,
        )
    } else {
        let cursor = state.cursor.min(file_len).max(eff_min);
        let done = stop == SearchStopReason::Bof || cursor <= eff_min;
        let fstop = if done && stop != SearchStopReason::Cancelled {
            SearchStopReason::Bof
        } else {
            stop
        };
        let from = if fstop == SearchStopReason::Bof {
            eff_min
        } else {
            cursor
        };
        (from.min(start_clamped), fstop, done)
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
        is_hex,
    }
}

fn finalize_state(
    direction: SearchDirection,
    state: ScanState,
    stop: SearchStopReason,
    is_hex: bool,
) -> StreamSearchResult {
    match direction {
        SearchDirection::Forward => finalize_forward(state, stop, is_hex),
        SearchDirection::Backward => finalize_backward(state, stop, is_hex),
    }
}

fn compute_forward_bounds(
    cursor: u64,
    eff_end: u64,
    rem: u64,
    budget: SearchBudget,
) -> (u64, u64) {
    let step_cap = (budget.chunk_bytes as u64).min(rem).max(1);
    let accept_end = cursor.saturating_add(step_cap).min(eff_end);
    let read_end = if accept_end >= eff_end {
        eff_end
    } else {
        accept_end
            .saturating_add(budget.overlap_bytes as u64)
            .min(eff_end)
    };
    (accept_end, read_end)
}

fn compute_backward_bounds(
    cursor: u64,
    eff_min: u64,
    file_len: u64,
    rem: u64,
    budget: SearchBudget,
    bwd_read_cap: Option<u64>,
) -> (u64, u64) {
    let avail = cursor.saturating_sub(eff_min);
    let step = (budget.chunk_bytes as u64).min(rem).min(avail).max(1);
    let chunk_start = cursor.saturating_sub(step).max(eff_min);
    let end_limit = bwd_read_cap.map_or(file_len, |cap| file_len.min(cap).max(cursor));
    let read_end = if cursor >= end_limit {
        end_limit
    } else {
        cursor
            .saturating_add(budget.overlap_bytes as u64)
            .min(end_limit)
    };
    (chunk_start, read_end)
}

fn sanitize_budget_for_matcher(mut budget: SearchBudget, min_overlap: usize) -> SearchBudget {
    if budget.chunk_bytes == 0 {
        budget.chunk_bytes = DEFAULT_STREAM_CHUNK_BYTES;
    } else if budget.chunk_bytes > MAX_STREAM_CHUNK_BYTES {
        budget.chunk_bytes = MAX_STREAM_CHUNK_BYTES;
    }
    let min_chunk = min_overlap.saturating_mul(2).max(1);
    if budget.chunk_bytes < min_chunk {
        budget.chunk_bytes = min_chunk.min(MAX_STREAM_CHUNK_BYTES);
    }
    let half = budget.chunk_bytes / 2;
    budget.overlap_bytes = budget.overlap_bytes.min(half).max(min_overlap.min(half));
    budget
}

/// Streams a directional, budget-bounded SIMD search over any [`BackingReadHandle`].
#[allow(clippy::too_many_arguments)]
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
#[allow(clippy::too_many_arguments)]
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
    stream_search_range(
        local_handle,
        file_path,
        query_str,
        query_mode,
        start_offset,
        None,
        direction,
        budget,
        cancel_token,
        on_progress,
    )
}

/// Streams a directional, budget-bounded SIMD search clamped by an optional `range_bound`
/// (exclusive upper bound for [`SearchDirection::Forward`], inclusive lower bound for
/// [`SearchDirection::Backward`]).
#[allow(clippy::too_many_arguments)]
pub fn stream_search_range(
    local_handle: &mut BackingReadHandle,
    file_path: &Path,
    query_str: &str,
    query_opts: impl Into<SearchQueryOptions>,
    start_offset: u64,
    range_bound: Option<u64>,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &AtomicBool,
    on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamSearchResult> {
    let parsed = ParsedSearchQuery::parse_with_options(query_str, query_opts.into())?;
    let Some(matcher) = parsed.matcher else {
        local_handle.guard_before_read()?;
        let file_len = local_handle.file_size();
        let clamped_start = start_offset.min(file_len);
        let end_stop = match direction {
            SearchDirection::Forward => SearchStopReason::Eof,
            SearchDirection::Backward => SearchStopReason::Bof,
        };
        return Ok(empty_result(
            direction,
            clamped_start,
            file_len,
            end_stop,
            parsed.is_hex,
        ));
    };
    let deadline = if budget.timeout_ms > 0 {
        Instant::now().checked_add(Duration::from_millis(budget.timeout_ms))
    } else {
        None
    };
    stream_search_compiled_range(
        local_handle,
        file_path,
        &matcher,
        start_offset,
        range_bound,
        direction,
        budget,
        deadline,
        cancel_token,
        None,
        on_progress,
    )
}

/// Internal pre-compiled range-clamped streaming search entry point used by both
/// single-slot and multi-slot orchestrators (compiling the matcher once and sharing
/// deadline + optional [`SearchScratch`] across slots).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_search_compiled_range(
    local_handle: &mut BackingReadHandle,
    file_path: &Path,
    matcher: &CompiledSearchMatcher,
    start_offset: u64,
    range_bound: Option<u64>,
    direction: SearchDirection,
    budget: SearchBudget,
    deadline: Option<Instant>,
    cancel_token: &AtomicBool,
    scratch: Option<&mut SearchScratch>,
    on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamSearchResult> {
    let is_hex = matches!(matcher, CompiledSearchMatcher::MaskedHex(_));
    local_handle.guard_before_read()?;
    let file_len = local_handle.file_size();
    let clamped_start = start_offset.min(file_len);
    let (range_min, range_max, end_stop) = match direction {
        SearchDirection::Forward => {
            let max_b = range_bound.map(|b| b.min(file_len)).unwrap_or(file_len);
            (clamped_start, max_b, SearchStopReason::Eof)
        }
        SearchDirection::Backward => {
            let min_b = range_bound.unwrap_or(0).min(file_len);
            (min_b, clamped_start, SearchStopReason::Bof)
        }
    };

    if cancel_token.load(Ordering::Relaxed) {
        return Ok(empty_result(
            direction,
            clamped_start,
            file_len,
            SearchStopReason::Cancelled,
            is_hex,
        ));
    }
    if file_len == 0
        || (direction == SearchDirection::Forward && clamped_start >= range_max)
        || (direction == SearchDirection::Backward && clamped_start <= range_min)
    {
        return Ok(empty_result(
            direction,
            clamped_start,
            file_len,
            end_stop,
            is_hex,
        ));
    }

    let budget = sanitize_budget_for_matcher(budget, matcher.min_overlap_bytes());
    if budget.max_matches == 0 {
        return Ok(empty_result(
            direction,
            clamped_start,
            file_len,
            SearchStopReason::MatchLimit,
            is_hex,
        ));
    }

    let mut state = ScanState::new(clamped_start, file_len, range_min, range_max, deadline);
    let mut ctx = ScanContext {
        file_path,
        matcher,
        direction,
        budget,
        cancel_token,
        on_progress,
    };

    let stop = execute_search_paths(local_handle, &mut ctx, &mut state, clamped_start, scratch)?;
    Ok(finalize_state(direction, state, stop, is_hex))
}

fn execute_search_paths(
    handle: &mut BackingReadHandle,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    clamped_start: u64,
    scratch: Option<&mut SearchScratch>,
) -> Result<SearchStopReason> {
    if handle.borrow_direct_slice().is_some() {
        let advised_len = if ctx.direction == SearchDirection::Forward {
            let len = state.eff_end().saturating_sub(clamped_start);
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
    scan_pread_stream_path(handle, ctx, state, scratch)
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
            SearchDirection::Forward => step_direct_forward(full_slice, ctx, state),
            SearchDirection::Backward => step_direct_backward(full_slice, file_len, ctx, state),
        };
        if let Some(reason) = stop {
            return Ok(Some(reason));
        }
    }
}

fn step_direct_forward(
    full_slice: &[u8],
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    let eff_end = state.eff_end();
    if state.cursor >= eff_end {
        return Some(SearchStopReason::Eof);
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Some(SearchStopReason::Budget);
    }
    let (accept_end, read_end) = compute_forward_bounds(state.cursor, eff_end, rem, ctx.budget);
    let ctx_start = state.cursor.saturating_sub(1);
    let haystack = &full_slice[ctx_start as usize..read_end as usize];
    let outcome = ctx.scan_chunk(haystack, ctx_start, state.cursor, accept_end, state);
    apply_forward_outcome(ctx, state, accept_end, eff_end, outcome)
}

fn step_direct_backward(
    full_slice: &[u8],
    file_len: u64,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    let eff_min = state.eff_min();
    if state.cursor <= eff_min {
        return Some(SearchStopReason::Bof);
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Some(SearchStopReason::Budget);
    }
    let (chunk_start, read_end) = compute_backward_bounds(
        state.cursor,
        eff_min,
        file_len,
        rem,
        ctx.budget,
        state.bwd_read_cap,
    );
    let ctx_start = chunk_start.saturating_sub(1);
    let haystack = &full_slice[ctx_start as usize..read_end as usize];
    let outcome = ctx.scan_chunk(haystack, ctx_start, chunk_start, state.cursor, state);
    apply_backward_outcome(ctx, state, chunk_start, eff_min, outcome)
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
    eff_end: u64,
) -> u64 {
    match last_match {
        Some((s, e)) if s == e => e.saturating_add(1).min(eff_end),
        Some((_, e)) => e.max(old_cursor).min(eff_end),
        None => fallback.min(eff_end),
    }
}

pub(crate) fn apply_forward_outcome(
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    accept_end: u64,
    eff_end: u64,
    outcome: ChunkScanOutcome,
) -> Option<SearchStopReason> {
    let old_cursor = state.cursor;
    state.matches.extend(outcome.matches);

    if outcome.cancelled || outcome.timed_out {
        let adv = resume_offset_after_partial_forward(
            outcome.last_match_range,
            old_cursor,
            old_cursor,
            eff_end,
        );
        advance_forward_state(state, old_cursor, adv);
        ctx.emit_progress(state);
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
            eff_end,
        );
        advance_forward_state(state, old_cursor, adv);
        ctx.emit_progress(state);
        return Some(SearchStopReason::MatchLimit);
    }

    let next_cursor = match outcome.last_match_range {
        Some((_, e)) => accept_end.max(e).min(eff_end),
        None => accept_end.min(eff_end),
    };
    advance_forward_state(state, old_cursor, next_cursor);
    ctx.emit_progress(state);

    if state.cursor >= eff_end {
        return Some(SearchStopReason::Eof);
    }
    if state.bytes_remaining_in_budget(ctx.budget) == 0 || state.timed_out() {
        return Some(SearchStopReason::Budget);
    }
    None
}

pub(crate) fn apply_backward_outcome(
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    chunk_start: u64,
    eff_min: u64,
    outcome: ChunkScanOutcome,
) -> Option<SearchStopReason> {
    if outcome.cancelled || outcome.timed_out {
        ctx.emit_progress(state);
        return Some(if outcome.cancelled {
            SearchStopReason::Cancelled
        } else {
            SearchStopReason::Budget
        });
    }

    let old_cursor = state.cursor;
    if let Some(min_start) = outcome.matches.iter().map(|m| m.start).min() {
        state.bwd_read_cap = Some(match state.bwd_read_cap {
            Some(prev) => prev.min(min_start),
            None => min_start,
        });
    }
    state.matches.extend(outcome.matches);
    state.bytes_scanned = state
        .bytes_scanned
        .saturating_add(old_cursor.saturating_sub(chunk_start));
    state.cursor = chunk_start;
    state.scanned_from = state.scanned_from.min(chunk_start);
    ctx.emit_progress(state);

    if !outcome.limit_hit && state.cursor <= eff_min {
        return Some(SearchStopReason::Bof);
    }
    if outcome.limit_hit || state.matches.len() >= ctx.budget.max_matches {
        return Some(SearchStopReason::MatchLimit);
    }
    if state.bytes_remaining_in_budget(ctx.budget) == 0 || state.timed_out() {
        return Some(SearchStopReason::Budget);
    }
    None
}

/// Convenience formatter extracting `(start, end)` match offset pairs for testing/debugging.
pub fn format_stream_match_offsets(result: &StreamSearchResult) -> Vec<(u64, u64)> {
    result.matches.iter().map(|m| (m.start, m.end)).collect()
}

/// Pre-compiled bidirectional TUI wrapper running forward and backward streaming scans
/// around `cursor_offset` while compiling the matcher only once.
pub(crate) fn stream_search_bidirectional_compiled(
    handle: &BackingReadHandle,
    file_path: &Path,
    matcher: &CompiledSearchMatcher,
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
    let mut scratch = SearchScratch::new();
    let fwd = stream_search_compiled_range(
        &mut shared_handle,
        file_path,
        matcher,
        cursor_offset,
        None,
        SearchDirection::Forward,
        budget,
        None,
        cancel_token,
        Some(&mut scratch),
        None,
    )?;
    if fwd.stop_reason == SearchStopReason::Cancelled {
        return Err(Error::RegexError("Cancelled".to_string()));
    }
    let bwd = stream_search_compiled_range(
        &mut shared_handle,
        file_path,
        matcher,
        cursor_offset,
        None,
        SearchDirection::Backward,
        budget,
        None,
        cancel_token,
        Some(&mut scratch),
        None,
    )?;
    if bwd.stop_reason == SearchStopReason::Cancelled {
        return Err(Error::RegexError("Cancelled".to_string()));
    }
    Ok((fwd, bwd))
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
    let parsed = ParsedSearchQuery::parse_with_mode(query_str, QueryMode::Auto)?;
    let Some(matcher) = parsed.matcher.as_ref() else {
        let mut local = handle.clone();
        local.guard_before_read()?;
        let file_len = local.file_size();
        let clamped = cursor_offset.min(file_len);
        return Ok((
            empty_result(
                SearchDirection::Forward,
                clamped,
                file_len,
                SearchStopReason::Eof,
                parsed.is_hex,
            ),
            empty_result(
                SearchDirection::Backward,
                clamped,
                file_len,
                SearchStopReason::Bof,
                parsed.is_hex,
            ),
        ));
    };
    stream_search_bidirectional_compiled(
        handle,
        file_path,
        matcher,
        cursor_offset,
        target_per_direction,
        chunk_bytes,
        cancel_token,
    )
}
