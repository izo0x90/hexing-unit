//! Multi-slot resumable streaming search orchestrator over open [`crate::slots::FileSlot`] handles.
//!
//! Compiles the query matcher once, reuses a single lazy [`SearchScratch`] buffer across
//! `PagedPread` slots, enforces a single global `(max_matches, max_scan_bytes, timeout_ms)`
//! budget without `0 == unlimited` wraparound, and emits cumulative monotonic progress.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backing::{BackingReadHandle, ByteRange};
use crate::hex_pattern::CompiledSearchMatcher;
use crate::search::{GrepMatch, ParsedSearchQuery, SearchQueryOptions};
use crate::search_stream::{
    stream_search_compiled_range, SearchBudget, SearchDirection, SearchScratch, SearchStopReason,
    StreamSearchResult,
};
use crate::slots::SlotId;
use crate::{Error, Result};

/// Target scope for unified single-slot and cross-slot search operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchScope {
    FocusSlot,
    ExplicitSlots(Vec<SlotId>),
    AllSlots,
}

impl SearchScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FocusSlot => "slot",
            Self::ExplicitSlots(_) => "slots",
            Self::AllSlots => "all_slots",
        }
    }
}

/// Snapshot target descriptor handed to [`stream_search_slots`] so scanning runs
/// completely lock-free on worker threads without holding `SlotManager` borrows.
#[derive(Clone)]
pub struct CrossSlotTarget {
    pub slot_id: SlotId,
    pub path: PathBuf,
    pub handle: BackingReadHandle,
    pub file_size: u64,
    pub range: Option<ByteRange>,
}

/// Single search match tagged with the originating [`SlotId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossSlotMatch {
    pub slot_id: SlotId,
    pub matched: GrepMatch,
}

/// Per-slot scan telemetry recorded during multi-slot search for accurate per-slot history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossSlotScanStat {
    pub slot_id: SlotId,
    pub start_offset: u64,
    pub next_offset: Option<u64>,
    pub match_count: usize,
    pub first_match_offset: Option<u64>,
    pub last_match_offset: Option<u64>,
    pub bytes_scanned: u64,
    pub stop_reason: SearchStopReason,
    pub done: bool,
}

/// Resumable multi-slot search result serialized to TOON v4.4 or surfaced in the TUI picker.
#[derive(Debug, Clone)]
pub struct CrossSlotSearchResult {
    pub matches: Vec<CrossSlotMatch>,
    pub slot_stats: Vec<CrossSlotScanStat>,
    pub slots_scanned: Vec<SlotId>,
    pub slots_completed: Vec<SlotId>,
    pub slots_remaining: Vec<SlotId>,
    pub next_slot_id: Option<SlotId>,
    pub next_offset: Option<u64>,
    pub stop_reason: SearchStopReason,
    pub done: bool,
    pub bytes_scanned: u64,
    pub direction: SearchDirection,
    pub is_hex: bool,
}

fn target_bounds(target: &CrossSlotTarget) -> (u64, u64) {
    match target.range {
        Some(r) => r.clamp_to(target.file_size),
        None => (0, target.file_size),
    }
}

fn slot_start_offset(
    idx: usize,
    resume_idx: usize,
    target: &CrossSlotTarget,
    start_offset: Option<u64>,
    direction: SearchDirection,
) -> u64 {
    let (r_start, r_end) = target_bounds(target);
    if idx == resume_idx {
        match direction {
            SearchDirection::Forward => start_offset.unwrap_or(r_start).clamp(r_start, r_end),
            SearchDirection::Backward => start_offset.unwrap_or(r_end).clamp(r_start, r_end),
        }
    } else {
        match direction {
            SearchDirection::Forward => r_start,
            SearchDirection::Backward => r_end,
        }
    }
}

fn planned_total_bytes(
    targets: &[CrossSlotTarget],
    resume_idx: usize,
    start_offset: Option<u64>,
    direction: SearchDirection,
) -> u64 {
    let mut total = 0u64;
    for (idx, target) in targets.iter().enumerate().skip(resume_idx) {
        let (r_start, r_end) = target_bounds(target);
        let start = slot_start_offset(idx, resume_idx, target, start_offset, direction);
        let span = match direction {
            SearchDirection::Forward => r_end.saturating_sub(start),
            SearchDirection::Backward => start.saturating_sub(r_start),
        };
        total = total.saturating_add(span);
    }
    total
}

fn check_pre_slot_stop(
    matches_len: usize,
    bytes_scanned: u64,
    budget: SearchBudget,
    deadline: Option<Instant>,
    cancel_token: &AtomicBool,
) -> Option<SearchStopReason> {
    if cancel_token.load(Ordering::Relaxed) {
        return Some(SearchStopReason::Cancelled);
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return Some(SearchStopReason::Budget);
    }
    if budget.max_scan_bytes > 0 && bytes_scanned >= budget.max_scan_bytes {
        return Some(SearchStopReason::Budget);
    }
    if matches_len >= budget.max_matches {
        return Some(SearchStopReason::MatchLimit);
    }
    None
}

fn empty_cross_slot_result(
    targets: &[CrossSlotTarget],
    direction: SearchDirection,
    is_hex: bool,
) -> CrossSlotSearchResult {
    let end_stop = match direction {
        SearchDirection::Forward => SearchStopReason::Eof,
        SearchDirection::Backward => SearchStopReason::Bof,
    };
    CrossSlotSearchResult {
        matches: Vec::new(),
        slot_stats: Vec::new(),
        slots_scanned: Vec::new(),
        slots_completed: targets.iter().map(|t| t.slot_id).collect(),
        slots_remaining: Vec::new(),
        next_slot_id: None,
        next_offset: None,
        stop_reason: end_stop,
        done: true,
        bytes_scanned: 0,
        direction,
        is_hex,
    }
}

struct MultiSlotState {
    matches: Vec<CrossSlotMatch>,
    slot_stats: Vec<CrossSlotScanStat>,
    slots_scanned: Vec<SlotId>,
    slots_completed: Vec<SlotId>,
    bytes_scanned: u64,
    total_planned: u64,
    deadline: Option<Instant>,
    scratch: SearchScratch,
}

impl MultiSlotState {
    fn new(
        targets: &[CrossSlotTarget],
        resume_idx: usize,
        start_offset: Option<u64>,
        direction: SearchDirection,
        budget: SearchBudget,
    ) -> Self {
        let deadline = if budget.timeout_ms > 0 {
            Instant::now().checked_add(Duration::from_millis(budget.timeout_ms))
        } else {
            None
        };
        Self {
            matches: Vec::new(),
            slot_stats: Vec::new(),
            slots_scanned: Vec::new(),
            slots_completed: targets[..resume_idx].iter().map(|t| t.slot_id).collect(),
            bytes_scanned: 0,
            total_planned: planned_total_bytes(targets, resume_idx, start_offset, direction),
            deadline,
            scratch: SearchScratch::new(),
        }
    }

    fn into_stopped(
        self,
        remaining: &[CrossSlotTarget],
        next_slot_id: SlotId,
        next_offset: u64,
        stop_reason: SearchStopReason,
        direction: SearchDirection,
        is_hex: bool,
    ) -> CrossSlotSearchResult {
        CrossSlotSearchResult {
            matches: self.matches,
            slot_stats: self.slot_stats,
            slots_scanned: self.slots_scanned,
            slots_completed: self.slots_completed,
            slots_remaining: remaining.iter().map(|t| t.slot_id).collect(),
            next_slot_id: Some(next_slot_id),
            next_offset: Some(next_offset),
            stop_reason,
            done: false,
            bytes_scanned: self.bytes_scanned,
            direction,
            is_hex,
        }
    }

    fn into_done(self, direction: SearchDirection, is_hex: bool) -> CrossSlotSearchResult {
        let stop_reason = match direction {
            SearchDirection::Forward => SearchStopReason::Eof,
            SearchDirection::Backward => SearchStopReason::Bof,
        };
        CrossSlotSearchResult {
            matches: self.matches,
            slot_stats: self.slot_stats,
            slots_scanned: self.slots_scanned,
            slots_completed: self.slots_completed,
            slots_remaining: Vec::new(),
            next_slot_id: None,
            next_offset: None,
            stop_reason,
            done: true,
            bytes_scanned: self.bytes_scanned,
            direction,
            is_hex,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_one_target(
    target: &CrossSlotTarget,
    matcher: &CompiledSearchMatcher,
    slot_start: u64,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &AtomicBool,
    state: &mut MultiSlotState,
    on_progress: &mut Option<&mut dyn FnMut(u64, u64)>,
) -> Result<StreamSearchResult> {
    let rem_matches = budget.max_matches.saturating_sub(state.matches.len());
    let rem_bytes = if budget.max_scan_bytes == 0 {
        0
    } else {
        budget.max_scan_bytes.saturating_sub(state.bytes_scanned)
    };
    let slot_budget = SearchBudget {
        max_matches: rem_matches,
        max_scan_bytes: rem_bytes,
        timeout_ms: 0,
        ..budget
    };
    let mut local_handle = target.handle.clone();
    let prior_bytes = state.bytes_scanned;
    let total_planned = state.total_planned;
    let has_progress = on_progress.is_some();
    let mut progress_bridge = |slot_done: u64, _slot_total: u64| {
        if let Some(cb) = on_progress.as_deref_mut() {
            let cum = prior_bytes.saturating_add(slot_done);
            cb(cum, total_planned.max(cum));
        }
    };
    let cb_opt: Option<&mut dyn FnMut(u64, u64)> = if has_progress {
        Some(&mut progress_bridge)
    } else {
        None
    };

    let (r_start, r_end) = target_bounds(target);
    let range_bound = target.range.map(|_| match direction {
        SearchDirection::Forward => r_end,
        SearchDirection::Backward => r_start,
    });
    stream_search_compiled_range(
        &mut local_handle,
        &target.path,
        matcher,
        slot_start,
        range_bound,
        direction,
        slot_budget,
        state.deadline,
        cancel_token,
        Some(&mut state.scratch),
        cb_opt,
    )
}

fn resolve_resume_idx(
    targets: &[CrossSlotTarget],
    resume_slot_id: Option<SlotId>,
) -> Result<usize> {
    match resume_slot_id {
        Some(rid) => targets.iter().position(|t| t.slot_id == rid).ok_or_else(|| {
            Error::InvalidOperation(format!(
                "resume_slot_id '{}' is not present in target slots",
                rid
            ))
        }),
        None => Ok(0),
    }
}

fn record_target_result(
    state: &mut MultiSlotState,
    slot_id: SlotId,
    res: StreamSearchResult,
) -> bool {
    let first_match_offset = res.matches.first().map(|m| m.start);
    let last_match_offset = res.matches.last().map(|m| m.start);
    let match_count = res.matches.len();
    state.slot_stats.push(CrossSlotScanStat {
        slot_id,
        start_offset: res.start_offset,
        next_offset: res.next_offset,
        match_count,
        first_match_offset,
        last_match_offset,
        bytes_scanned: res.bytes_scanned,
        stop_reason: res.stop_reason,
        done: res.done,
    });
    state.bytes_scanned = state.bytes_scanned.saturating_add(res.bytes_scanned);
    state.slots_scanned.push(slot_id);
    for matched in res.matches {
        state.matches.push(CrossSlotMatch { slot_id, matched });
    }
    if res.done {
        state.slots_completed.push(slot_id);
    }
    res.done
}

/// Runs a resumable, budget-bounded SIMD search across an ordered slice of [`CrossSlotTarget`]s.
///
/// - `resume_slot_id`: optional slot in `targets` where pagination resumes (slots prior to it
///   are recorded in `slots_completed`).
/// - `start_offset`: applies ONLY to the first/resumed slot (`0` Forward / `file_size` Backward
///   when `None`); subsequent slots always scan from their full boundary.
#[allow(clippy::too_many_arguments)]
pub fn stream_search_slots(
    targets: &[CrossSlotTarget],
    query_str: &str,
    query_opts: impl Into<SearchQueryOptions>,
    resume_slot_id: Option<SlotId>,
    start_offset: Option<u64>,
    direction: SearchDirection,
    budget: SearchBudget,
    cancel_token: &AtomicBool,
    mut on_progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<CrossSlotSearchResult> {
    let parsed = ParsedSearchQuery::parse_with_options(query_str, query_opts.into())?;
    let is_hex = parsed.is_hex;
    if targets.is_empty() {
        return Ok(empty_cross_slot_result(targets, direction, is_hex));
    }
    let resume_idx = resolve_resume_idx(targets, resume_slot_id)?;
    let Some(matcher) = parsed.matcher else {
        return Ok(empty_cross_slot_result(targets, direction, is_hex));
    };

    let mut state = MultiSlotState::new(targets, resume_idx, start_offset, direction, budget);
    for idx in resume_idx..targets.len() {
        let target = &targets[idx];
        let slot_start = slot_start_offset(idx, resume_idx, target, start_offset, direction);
        if let Some(reason) = check_pre_slot_stop(
            state.matches.len(),
            state.bytes_scanned,
            budget,
            state.deadline,
            cancel_token,
        ) {
            return Ok(state.into_stopped(
                &targets[idx..],
                target.slot_id,
                slot_start,
                reason,
                direction,
                is_hex,
            ));
        }
        let res = scan_one_target(
            target,
            &matcher,
            slot_start,
            direction,
            budget,
            cancel_token,
            &mut state,
            &mut on_progress,
        )?;
        let (next_off, reason) = (res.next_offset.unwrap_or(slot_start), res.stop_reason);
        if !record_target_result(&mut state, target.slot_id, res) {
            return Ok(state.into_stopped(
                &targets[idx..],
                target.slot_id,
                next_off,
                reason,
                direction,
                is_hex,
            ));
        }
    }
    Ok(state.into_done(direction, is_hex))
}
