//! Cross-slot streaming search, binary comparison (`compare_slots`), match context
//! chunking, per-slot search history, and derived-slot orchestration on [`FileEngine`].

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::backing::BackingReadHandle;
use crate::config::MAX_CROSS_SLOT_TARGETS;
use crate::cross_slot::{CrossSlotSearchResult, CrossSlotTarget, SearchScope};
use crate::diff_stream::{DiffBudget, StreamDiffResult};
use crate::engine::{EngineSignal, FileEngine, SlotSliceRead};
use crate::search::{GrepSearchResult, GrepSearchState, QueryMode, SearchQueryOptions};
use crate::search_context::{
    compute_match_context_window, read_handle_slice_into, split_context_read,
    validate_read_context_bounds, ContextReadResult, MatchContext, SearchHistoryEntry,
};
use crate::search_stream::{SearchBudget, SearchDirection, StreamSearchResult};
use crate::slots::{OpenSlotResult, SlotId, SlotOrigin};
use crate::{Error, Result};

fn query_mode_label(opts: SearchQueryOptions, is_hex: bool) -> &'static str {
    match opts.mode {
        QueryMode::Hex => "hex",
        QueryMode::Text => "text",
        QueryMode::Auto => {
            if is_hex {
                "hex"
            } else {
                "text"
            }
        }
    }
}

fn entry_from_stream_result(
    query: &str,
    mode: &str,
    result: &StreamSearchResult,
) -> SearchHistoryEntry {
    SearchHistoryEntry {
        seq: 0,
        query: query.to_string(),
        mode: mode.to_string(),
        direction: result.direction,
        start_offset: result.start_offset,
        next_offset: result.next_offset,
        match_count: result.matches.len(),
        first_match_offset: result.matches.first().map(|m| m.start),
        last_match_offset: result.matches.last().map(|m| m.start),
        bytes_scanned: result.bytes_scanned,
        stop_reason: result.stop_reason,
        done: result.done,
    }
}

fn entry_from_grep_result(result: &GrepSearchResult) -> SearchHistoryEntry {
    SearchHistoryEntry {
        seq: 0,
        query: result.query.clone(),
        mode: if result.is_hex { "hex" } else { "text" }.to_string(),
        direction: SearchDirection::Forward,
        start_offset: result.start_offset,
        next_offset: result
            .has_more_forward
            .then(|| result.matches.last().map(|m| m.end))
            .flatten(),
        match_count: result.matches.len(),
        first_match_offset: result.matches.first().map(|m| m.start),
        last_match_offset: result.matches.last().map(|m| m.start),
        bytes_scanned: result.bytes_scanned,
        stop_reason: result.stop_reason,
        done: result.done,
    }
}

impl FileEngine {
    /// Registers an in-memory derived stream as a first-class slot (Lego Stud 4),
    /// maintaining exact Focus Slot mirror invariants and invalidating stale `compare_state`.
    pub fn open_derived_slot(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        self.open_derived_slot_inner(label, data, origin, focus, true)
    }

    pub(crate) fn open_derived_slot_prechecked(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        self.open_derived_slot_inner(label, data, origin, focus, false)
    }

    fn open_derived_slot_inner(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
        refresh_auto_budget: bool,
    ) -> Result<OpenSlotResult> {
        let prev_focus = self.slots.focus_id();
        let will_touch_focus = focus || prev_focus.is_none();
        let saved_focus = if will_touch_focus && prev_focus.is_some() {
            self.cancel_and_join_search();
            self.save_focus_slot_state();
            true
        } else {
            false
        };

        let open_res = if refresh_auto_budget {
            self.slots.open_derived_slot(label, data, origin, focus)
        } else {
            self.slots.open_derived_slot_prechecked(label, data, origin, focus)
        };
        let result = match open_res {
            Ok(res) => res,
            Err(err) => {
                if saved_focus {
                    self.load_focus_slot_state();
                }
                return Err(err);
            }
        };

        self.finish_slot_open(&result, saved_focus, prev_focus);
        Ok(result)
    }

    /// Resolves the live [`GrepSearchState`] for a Focus or Ambient slot (accounting for
    /// `FileEngine`'s live Focus mirror so Focus Slot history is never read as empty).
    pub(crate) fn slot_grep_state_ref(
        &self,
        slot_id: Option<SlotId>,
    ) -> Result<(SlotId, &GrepSearchState)> {
        let slot = self.slots.resolve_target(slot_id)?;
        let resolved_id = slot.id;
        if Some(resolved_id) == self.slots.focus_id() {
            Ok((resolved_id, &self.grep_state))
        } else {
            Ok((resolved_id, &slot.grep_state))
        }
    }

    /// Mutable Focus/Ambient-safe accessor for a slot's live [`GrepSearchState`].
    pub(crate) fn slot_grep_state_mut(
        &mut self,
        slot_id: Option<SlotId>,
    ) -> Result<(SlotId, &mut GrepSearchState)> {
        let resolved_id = self.slots.resolve_target(slot_id)?.id;
        if Some(resolved_id) == self.slots.focus_id() {
            Ok((resolved_id, &mut self.grep_state))
        } else {
            let slot = self.slots.resolve_target_mut(Some(resolved_id))?;
            Ok((resolved_id, &mut slot.grep_state))
        }
    }

    /// Records a [`SearchHistoryEntry`] on `slot_id` (routing Focus Slot to `self.grep_state`).
    pub fn record_slot_search_history(&mut self, slot_id: SlotId, entry: SearchHistoryEntry) {
        if let Ok((_, gs)) = self.slot_grep_state_mut(Some(slot_id)) {
            gs.history.record(entry);
        }
    }

    pub(crate) fn record_grep_result_for_focus(&mut self, result: &GrepSearchResult) {
        if result.query.is_empty() {
            return;
        }
        self.grep_state
            .history
            .record(entry_from_grep_result(result));
    }

    pub(crate) fn record_grep_result_for_slot(
        &mut self,
        slot_id: SlotId,
        result: &GrepSearchResult,
    ) {
        if result.query.is_empty() {
            return;
        }
        self.record_slot_search_history(slot_id, entry_from_grep_result(result));
    }

    /// Returns `(resolved_slot_id, total_entries, recent_entries)` for `slot_id`.
    pub fn slot_search_history(
        &self,
        slot_id: Option<SlotId>,
        limit: usize,
    ) -> Result<(SlotId, usize, Vec<SearchHistoryEntry>)> {
        let (resolved_id, gs) = self.slot_grep_state_ref(slot_id)?;
        Ok((resolved_id, gs.history.len(), gs.history.recent(limit)))
    }

    /// Clears all search history entries on `slot_id` and returns `(resolved_slot_id, cleared)`.
    pub fn clear_slot_search_history(&mut self, slot_id: Option<SlotId>) -> Result<(SlotId, usize)> {
        let (resolved_id, gs) = self.slot_grep_state_mut(slot_id)?;
        let cleared = gs.history.clear();
        Ok((resolved_id, cleared))
    }

    /// Runs a resumable directional streaming SIMD search over the Focus Slot or an
    /// Ambient Slot, storing discovered matches and search history on that slot.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_search_slot(
        &mut self,
        slot_id: Option<SlotId>,
        query: &str,
        query_mode: impl Into<SearchQueryOptions>,
        start_offset: u64,
        direction: SearchDirection,
        budget: SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<StreamSearchResult> {
        self.stream_search_slot_range(
            slot_id,
            query,
            query_mode,
            start_offset,
            None,
            direction,
            budget,
            cancel_token,
            on_progress,
        )
    }

    /// Range-clamped variant of [`Self::stream_search_slot`] supporting optional `range_bound`.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_search_slot_range(
        &mut self,
        slot_id: Option<SlotId>,
        query: &str,
        query_mode: impl Into<SearchQueryOptions>,
        start_offset: u64,
        range_bound: Option<u64>,
        direction: SearchDirection,
        budget: SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<StreamSearchResult> {
        let query_opts = query_mode.into();
        let targets_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if targets_focus {
            self.cancel_and_join_search();
        }
        let focus_id = self.slots.focus_id();
        let (resolved_id, file_path, mut read_handle, file_len) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            (
                slot.id,
                slot.path.clone(),
                slot.read_handle(),
                slot.file_size(),
            )
        };
        if Some(resolved_id) == focus_id {
            self.clamp_focus_cursor_to_len(file_len);
        }

        let result = crate::search_stream::stream_search_range(
            &mut read_handle,
            &file_path,
            query,
            query_opts,
            start_offset,
            range_bound,
            direction,
            budget,
            cancel_token,
            on_progress,
        )?;

        let mode_label = query_mode_label(query_opts, result.is_hex);
        self.store_slot_stream_matches(resolved_id, query, mode_label, direction, &result);
        Ok(result)
    }

    fn store_slot_stream_matches(
        &mut self,
        resolved_id: SlotId,
        query: &str,
        mode_label: &str,
        direction: SearchDirection,
        result: &StreamSearchResult,
    ) {
        let active_idx = if result.matches.is_empty() {
            None
        } else if direction == SearchDirection::Backward {
            Some(result.matches.len() - 1)
        } else {
            Some(0)
        };
        let more_fwd = direction == SearchDirection::Forward && !result.done;
        let more_bwd = direction == SearchDirection::Backward && !result.done;
        let is_focus = Some(resolved_id) == self.slots.focus_id();
        if is_focus {
            self.is_dirty = true;
        }
        if let Ok((_, gs)) = self.slot_grep_state_mut(Some(resolved_id)) {
            gs.query = query.to_string();
            gs.matches = result.matches.clone();
            gs.active_match_index = active_idx;
            gs.has_more_forward = more_fwd;
            gs.has_more_backward = more_bwd;
            gs.error = None;
            if !query.is_empty() {
                gs.history
                    .record(entry_from_stream_result(query, mode_label, result));
            }
        }
    }

    fn resolve_scope_ids(&self, scope: &SearchScope) -> Result<Vec<SlotId>> {
        match scope {
            SearchScope::FocusSlot => {
                let fid = self.slots.focus_id().ok_or(Error::NoFileDataLoaded)?;
                Ok(vec![fid])
            }
            SearchScope::AllSlots => {
                let ids = self.slots.ordered_slot_ids();
                if ids.is_empty() {
                    return Err(Error::NoFileDataLoaded);
                }
                Ok(ids)
            }
            SearchScope::ExplicitSlots(ids) => {
                if ids.is_empty() {
                    return Err(Error::InvalidOperation(
                        "Explicit slot_ids must not be empty".to_string(),
                    ));
                }
                if ids.len() > MAX_CROSS_SLOT_TARGETS {
                    return Err(Error::InvalidOperation(format!(
                        "Explicit slot_ids exceeds maximum of {}",
                        MAX_CROSS_SLOT_TARGETS
                    )));
                }
                let mut seen = HashSet::with_capacity(ids.len());
                for &id in ids {
                    if !seen.insert(id) {
                        return Err(Error::InvalidOperation(format!(
                            "Duplicate slot_id '{}'",
                            id
                        )));
                    }
                    let _ = self.slots.resolve_target(Some(id))?;
                }
                Ok(ids.clone())
            }
        }
    }

    /// Probes freshness and clones lock-free [`CrossSlotTarget`] descriptors for `scope`.
    pub fn prepare_cross_slot_targets(
        &mut self,
        scope: &SearchScope,
    ) -> Result<Vec<CrossSlotTarget>> {
        let ids = self.resolve_scope_ids(scope)?;
        let focus_id = self.slots.focus_id();
        if focus_id.is_some_and(|fid| ids.contains(&fid)) {
            self.cancel_and_join_search();
        }
        let mut targets = Vec::with_capacity(ids.len());
        for id in ids {
            let (slot_id, path, handle, file_size) = {
                let slot = self.slots.resolve_target_mut(Some(id))?;
                let _ = slot.check_freshness();
                (
                    slot.id,
                    slot.path.clone(),
                    slot.read_handle(),
                    slot.file_size(),
                )
            };
            if Some(id) == focus_id {
                self.clamp_focus_cursor_to_len(file_size);
            }
            targets.push(CrossSlotTarget {
                slot_id,
                path,
                handle,
                file_size,
                range: None,
            });
        }
        Ok(targets)
    }

    fn clamp_focus_cursor_to_len(&mut self, len: u64) {
        if len == 0 {
            self.cursor_offset = 0;
        } else if self.cursor_offset >= len {
            self.cursor_offset = len.saturating_sub(1);
        }
    }

    /// Runs a resumable multi-slot streaming search over `scope`, recording per-slot search
    /// history on every scanned slot without overwriting the Focus Slot's active `grep_state.matches`.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_search_slots(
        &mut self,
        scope: SearchScope,
        query: &str,
        query_mode: impl Into<SearchQueryOptions>,
        resume_slot_id: Option<SlotId>,
        start_offset: Option<u64>,
        direction: SearchDirection,
        budget: SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<CrossSlotSearchResult> {
        let query_opts = query_mode.into();
        let targets = self.prepare_cross_slot_targets(&scope)?;
        let result = crate::cross_slot::stream_search_slots(
            &targets,
            query,
            query_opts,
            resume_slot_id,
            start_offset,
            direction,
            budget,
            cancel_token,
            on_progress,
        )?;
        if !query.is_empty() {
            let mode_label = query_mode_label(query_opts, result.is_hex);
            for stat in &result.slot_stats {
                self.record_slot_search_history(
                    stat.slot_id,
                    SearchHistoryEntry {
                        seq: 0,
                        query: query.to_string(),
                        mode: mode_label.to_string(),
                        direction: result.direction,
                        start_offset: stat.start_offset,
                        next_offset: stat.next_offset,
                        match_count: stat.match_count,
                        first_match_offset: stat.first_match_offset,
                        last_match_offset: stat.last_match_offset,
                        bytes_scanned: stat.bytes_scanned,
                        stop_reason: stat.stop_reason,
                        done: stat.done,
                    },
                );
            }
        }
        Ok(result)
    }

    /// Probes freshness on `slot_a` and `slot_b` and clones lock-free read handles for diffing.
    pub fn prepare_compare_handles(
        &mut self,
        slot_a: SlotId,
        slot_b: SlotId,
    ) -> Result<(BackingReadHandle, BackingReadHandle)> {
        let focus_id = self.slots.focus_id();
        let (handle_a, len_a) = {
            let sa = self.slots.resolve_target_mut(Some(slot_a))?;
            let _ = sa.check_freshness();
            (sa.read_handle(), sa.file_size())
        };
        if Some(slot_a) == focus_id {
            self.clamp_focus_cursor_to_len(len_a);
        }
        let handle_b = if slot_a == slot_b {
            handle_a.clone()
        } else {
            let (hb, len_b) = {
                let sb = self.slots.resolve_target_mut(Some(slot_b))?;
                let _ = sb.check_freshness();
                (sb.read_handle(), sb.file_size())
            };
            if Some(slot_b) == focus_id {
                self.clamp_focus_cursor_to_len(len_b);
            }
            hb
        };
        Ok((handle_a, handle_b))
    }

    /// Runs a resumable streaming binary comparison across two open slots (or two regions
    /// of the same slot when `slot_a == slot_b`) and caches discovered runs in `compare_state`.
    #[allow(clippy::too_many_arguments)]
    pub fn compare_slots(
        &mut self,
        slot_a: SlotId,
        offset_a: u64,
        len_a: Option<u64>,
        slot_b: SlotId,
        offset_b: u64,
        len_b: Option<u64>,
        budget: DiffBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<StreamDiffResult> {
        let (mut ha, mut hb) = self.prepare_compare_handles(slot_a, slot_b)?;
        let pre_size_a = ha.file_size();
        let pre_size_b = hb.file_size();
        let result = crate::diff_stream::stream_diff_handles(
            &mut ha,
            offset_a,
            len_a,
            &mut hb,
            offset_b,
            len_b,
            budget,
            cancel_token,
            on_progress,
        )?;
        self.install_compare_result(slot_a, slot_b, pre_size_a, pre_size_b, &result);
        Ok(result)
    }

    /// Steps through cached [`CompareState::diffs`] and jumps the active Focus Slot
    /// (focusing `slot_a` if neither compared slot is currently focused) to that diff offset.
    pub fn jump_diff(
        &mut self,
        forward: bool,
        cols: usize,
        rows: usize,
    ) -> Result<Option<(SlotId, u64)>> {
        self.invalidate_stale_compare_state();
        let Some(cs) = self.compare_state.as_mut() else {
            return Ok(None);
        };
        if cs.diffs.is_empty() {
            if !cs.done || (cs.tail_a_bytes == 0 && cs.tail_b_bytes == 0) {
                return Ok(None);
            }
            let (target_slot, target_off) = if cs.tail_a_bytes > 0 {
                (cs.slot_a, cs.tail_a_start)
            } else {
                (cs.slot_b, cs.tail_b_start)
            };
            if self.slots.focus_id() != Some(target_slot) {
                self.focus_slot(target_slot)?;
            }
            self.handle_signal(EngineSignal::JumpToOffset(target_off), cols, rows)?;
            self.is_dirty = true;
            return Ok(Some((target_slot, self.cursor_offset)));
        }
        let len = cs.diffs.len();
        let next_idx = match cs.active_diff_index {
            Some(i) if i < len && forward => (i + 1) % len,
            Some(0) => len - 1,
            Some(i) if i < len => i - 1,
            _ if forward => 0,
            _ => len - 1,
        };
        cs.active_diff_index = Some(next_idx);
        let Some(run) = cs.diffs.get(next_idx) else {
            return Ok(None);
        };
        let (slot_a, slot_b, off_a, off_b) = (cs.slot_a, cs.slot_b, run.offset_a, run.offset_b);

        let focus_id = self.slots.focus_id();
        let (target_slot, target_off) = if slot_a != slot_b && focus_id == Some(slot_b) {
            (slot_b, off_b)
        } else {
            if focus_id != Some(slot_a) {
                self.focus_slot(slot_a)?;
            }
            (slot_a, off_a)
        };
        self.handle_signal(EngineSignal::JumpToOffset(target_off), cols, rows)?;
        self.is_dirty = true;
        Ok(Some((target_slot, self.cursor_offset)))
    }

    /// Reads a bounded raw byte slice from a slot without SIGBUS or integer overflow.
    pub fn read_slot_slice(
        &mut self,
        slot_id: Option<SlotId>,
        offset: u64,
        length: usize,
        max_read_bytes: usize,
    ) -> Result<SlotSliceRead> {
        if length > max_read_bytes {
            return Err(Error::InvalidOperation(format!(
                "requested length {} exceeds max_read_bytes limit {}",
                length, max_read_bytes
            )));
        }

        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let resolved_id = slot.id;
        let file_size = slot.file_size();
        let mut stale = slot.stale;

        if length == 0 || offset >= file_size {
            return Ok(SlotSliceRead {
                slot_id: resolved_id,
                offset,
                bytes: Vec::new(),
                file_size,
                stale,
                eof: offset >= file_size,
            });
        }

        let clamped_len = file_size.saturating_sub(offset).min(length as u64) as usize;
        if let Some(pinned) = slot.find_fresh_pinned_slice(offset, clamped_len) {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(pinned.len()).map_err(|_| {
                Error::InvalidOperation("Failed to allocate slice buffer".to_string())
            })?;
            bytes.extend_from_slice(pinned);
            let eof = offset.saturating_add(bytes.len() as u64) >= file_size;
            return Ok(SlotSliceRead {
                slot_id: resolved_id,
                offset,
                bytes,
                file_size,
                stale,
                eof,
            });
        }

        let handle = slot.read_handle();
        let bytes = read_guarded_chunked(&handle, offset, clamped_len)?;
        let _ = slot.check_freshness();
        stale = stale || slot.stale;
        let updated_size = slot.file_size();
        let eof =
            offset.saturating_add(bytes.len() as u64) >= updated_size || bytes.len() < clamped_len;

        Ok(SlotSliceRead {
            slot_id: resolved_id,
            offset,
            bytes,
            file_size: updated_size,
            stale,
            eof,
        })
    }

    /// Reads a bounded context window `[anchor - before, anchor + after)` around `offset`
    /// (defaulting to the target slot's live clamped cursor), using fresh pins + guarded reads.
    pub fn read_slot_context(
        &mut self,
        slot_id: Option<SlotId>,
        offset: Option<u64>,
        before_bytes: u64,
        after_bytes: u64,
        max_read_bytes: usize,
    ) -> Result<ContextReadResult> {
        let (before, after) =
            validate_read_context_bounds(before_bytes, after_bytes, max_read_bytes)?;
        let anchor_offset = match offset {
            Some(off) => off,
            None => self.resolve_slot_cursor_offset(slot_id)?,
        };
        let (resolved_id, file_size, stale) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            (slot.id, slot.file_size(), slot.stale)
        };
        if anchor_offset > file_size {
            return Ok(ContextReadResult {
                slot_id: Some(resolved_id),
                anchor_offset,
                window_start: anchor_offset,
                window_end: anchor_offset,
                before_bytes: Vec::new(),
                after_bytes: Vec::new(),
                file_size,
                bof: false,
                eof: true,
                stale,
            });
        }
        let window_start = anchor_offset.saturating_sub(before as u64);
        let desired_end = anchor_offset
            .saturating_add(after as u64)
            .min(file_size);
        let desired_len = desired_end.saturating_sub(window_start) as usize;
        let read = self.read_slot_slice(
            Some(resolved_id),
            window_start,
            desired_len,
            max_read_bytes,
        )?;
        split_context_read(
            Some(resolved_id),
            anchor_offset,
            window_start,
            desired_len,
            read.bytes,
            read.file_size,
            stale || read.stale,
        )
    }

    /// Batch-reads bounded match contexts for one slot with a single freshness probe,
    /// fresh `PinnedRegion` fast-path lookup, single handle clone, and one reusable scratch buffer.
    pub fn read_match_contexts(
        &mut self,
        slot_id: SlotId,
        ranges: &[(u64, u64)],
        context_bytes: usize,
    ) -> Result<Vec<MatchContext>> {
        if ranges.is_empty() || context_bytes == 0 {
            return Ok(Vec::new());
        }
        let slot = self.slots.resolve_target_mut(Some(slot_id))?;
        let _ = slot.check_freshness();
        let file_size = slot.file_size();
        let handle = slot.read_handle();
        let mut scratch = Vec::new();
        let mut out = Vec::with_capacity(ranges.len());
        for &(m_start, m_end) in ranges {
            let (ctx_start, desired) =
                compute_match_context_window(m_start, m_end, context_bytes);
            let clamped = file_size.saturating_sub(ctx_start).min(desired as u64) as usize;
            if clamped == 0 {
                out.push(MatchContext {
                    ctx_start,
                    bytes: Vec::new(),
                });
                continue;
            }
            if let Some(pinned) = slot.find_fresh_pinned_slice(ctx_start, clamped) {
                out.push(MatchContext {
                    ctx_start,
                    bytes: pinned.to_vec(),
                });
                continue;
            }
            let got = read_handle_slice_into(&handle, ctx_start, desired, &mut scratch)?;
            out.push(MatchContext {
                ctx_start,
                bytes: scratch[..got].to_vec(),
            });
        }
        Ok(out)
    }

    /// Resolves, freshness-checks, and clamps the target slot's exact `cursor_offset`
    /// before performing a `PluginSlicePolicy::CursorSlice` or `read_context` read.
    pub fn resolve_slot_cursor_offset(&mut self, slot_id: Option<SlotId>) -> Result<u64> {
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if is_focus {
            self.sync_focus_slot_metadata();
        }
        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let file_len = slot.file_size();
        let raw_cursor = if is_focus {
            self.cursor_offset
        } else {
            slot.cursor_offset
        };
        let cursor = if file_len == 0 {
            0
        } else {
            raw_cursor.min(file_len.saturating_sub(1))
        };
        slot.cursor_offset = cursor;
        if is_focus {
            self.cursor_offset = cursor;
        }
        Ok(cursor)
    }

    /// Resolves and clamps the cursor & aligned viewport start for an agent render request.
    fn resolve_slot_agent_window(
        &mut self,
        slot_id: Option<SlotId>,
        eff_cols: usize,
        desired: usize,
        is_focus: bool,
    ) -> Result<(SlotId, u64, u64)> {
        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let file_len = slot.file_size();
        let raw_cursor = if is_focus {
            self.cursor_offset
        } else {
            slot.cursor_offset
        };
        let cursor = if file_len == 0 {
            0
        } else {
            raw_cursor.min(file_len.saturating_sub(1))
        };
        slot.cursor_offset = cursor;
        let cur_start = slot.view.viewport_start_offset();
        let cur_end = cur_start.saturating_add(desired as u64);
        let start = if cursor < cur_start || cursor >= cur_end {
            if is_focus {
                self.transformer.align_to_row_start(cursor, eff_cols)
            } else {
                slot.ensure_transformer_with_width_mode(self.hex_width_mode)
                    .align_to_row_start(cursor, eff_cols)
            }
        } else {
            cur_start
        };
        let resolved_id = slot.id;
        if is_focus {
            self.cursor_offset = cursor;
        }
        Ok((resolved_id, start, cursor))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_focus_agent_view(
        &mut self,
        resolved_id: SlotId,
        bytes: &[u8],
        eff_cols: usize,
        eff_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        stale: bool,
    ) -> Result<(String, String, bool)> {
        let source = if self.transformer.wants_byte_source() {
            self.slots
                .resolve_target(Some(resolved_id))
                .ok()
                .map(|s| s.read_handle())
        } else {
            None
        };
        self.transformer.set_diff_highlights(&[]);
        self.transformer.transform_bounded_with_source(
            bytes,
            eff_cols,
            eff_rows,
            start_offset,
            cursor_offset,
            &self.grep_state.matches,
            self.grep_state.active_match_index,
            source.as_ref(),
        )?;
        self.is_dirty = true;
        Ok((
            self.transformer.id().to_string(),
            self.active_agent_representation().to_string(),
            stale,
        ))
    }

    /// Renders a bounded, SIGBUS-safe TOON viewport for either Focus or Ambient slot.
    pub fn render_slot_agent_view(
        &mut self,
        slot_id: Option<SlotId>,
        cols: usize,
        rows: usize,
    ) -> Result<(String, String, bool)> {
        let eff_cols = cols.clamp(1, crate::config::MAX_MCP_COLS);
        let max_rows = (crate::config::MAX_MCP_VIEWPORT_BYTES / eff_cols).max(1);
        let eff_rows = rows.clamp(1, crate::config::MAX_MCP_ROWS.min(max_rows));
        let desired = eff_cols
            .saturating_mul(eff_rows)
            .min(crate::config::MAX_MCP_VIEWPORT_BYTES);
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();

        let (resolved_id, start_offset, cursor_offset) =
            self.resolve_slot_agent_window(slot_id, eff_cols, desired, is_focus)?;
        let slice = self.read_slot_slice(
            Some(resolved_id),
            start_offset,
            desired,
            crate::config::MAX_MCP_VIEWPORT_BYTES,
        )?;
        if is_focus {
            return self.render_focus_agent_view(
                resolved_id,
                &slice.bytes,
                eff_cols,
                eff_rows,
                start_offset,
                cursor_offset,
                slice.stale,
            );
        }
        let width_mode = self.hex_width_mode;
        let slot = self.slots.resolve_target_mut(Some(resolved_id))?;
        let _ = slot.ensure_transformer_with_width_mode(width_mode);
        let view_id = slot.view_id.clone();
        let source = slot
            .transformer
            .as_ref()
            .is_some_and(|t| t.wants_byte_source())
            .then(|| slot.read_handle());
        if let Some(transformer) = slot.transformer.as_deref_mut() {
            transformer.transform_bounded_with_source(
                &slice.bytes,
                eff_cols,
                eff_rows,
                start_offset,
                cursor_offset,
                &slot.grep_state.matches,
                slot.grep_state.active_match_index,
                source.as_ref(),
            )?;
            return Ok((
                view_id,
                transformer.get_agent_representation().to_string(),
                slice.stale,
            ));
        }
        Ok((view_id, String::new(), slice.stale))
    }
}

fn read_guarded_chunked(
    handle: &BackingReadHandle,
    offset: u64,
    clamped_len: usize,
) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let _ = read_handle_slice_into(handle, offset, clamped_len, &mut buf)?;
    Ok(buf)
}

