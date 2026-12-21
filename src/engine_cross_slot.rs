//! Cross-slot streaming search, binary comparison (`compare_slots`), and derived-slot
//! orchestration on [`FileEngine`].

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::backing::BackingReadHandle;
use crate::config::MAX_CROSS_SLOT_TARGETS;
use crate::cross_slot::{CrossSlotSearchResult, CrossSlotTarget, SearchScope};
use crate::diff_stream::{DiffBudget, StreamDiffResult};
use crate::engine::{CompareState, EngineSignal, FileEngine};
use crate::search::QueryMode;
use crate::search_stream::{SearchBudget, SearchDirection, StreamSearchResult};
use crate::slots::{OpenSlotResult, SlotId, SlotOrigin};
use crate::{Error, Result};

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
        let prev_focus = self.slots.focus_id();
        let will_touch_focus = focus || prev_focus.is_none();
        let saved_focus = if will_touch_focus && prev_focus.is_some() {
            self.cancel_and_join_search();
            self.save_focus_slot_state();
            true
        } else {
            false
        };

        let result = match self.slots.open_derived_slot(label, data, origin, focus) {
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

    /// Runs a resumable directional streaming SIMD search over the Focus Slot or an
    /// Ambient Slot, storing discovered matches on that slot.
    pub fn stream_search_slot(
        &mut self,
        slot_id: Option<SlotId>,
        query: &str,
        query_mode: QueryMode,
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
    pub fn stream_search_slot_range(
        &mut self,
        slot_id: Option<SlotId>,
        query: &str,
        query_mode: QueryMode,
        start_offset: u64,
        range_bound: Option<u64>,
        direction: SearchDirection,
        budget: SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<StreamSearchResult> {
        let targets_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if targets_focus {
            self.cancel_and_join_search();
        }
        let focus_id = self.slots.focus_id();
        let (resolved_id, file_path, mut read_handle, file_len) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            (slot.id, slot.path.clone(), slot.read_handle(), slot.file_size())
        };
        if Some(resolved_id) == focus_id {
            self.clamp_focus_cursor_to_len(file_len);
        }

        let result = crate::search_stream::stream_search_range(
            &mut read_handle,
            &file_path,
            query,
            query_mode,
            start_offset,
            range_bound,
            direction,
            budget,
            cancel_token,
            on_progress,
        )?;

        self.store_slot_stream_matches(resolved_id, query, direction, &result);
        Ok(result)
    }

    fn store_slot_stream_matches(
        &mut self,
        resolved_id: SlotId,
        query: &str,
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
        let target_state = if Some(resolved_id) == self.slots.focus_id() {
            self.is_dirty = true;
            Some(&mut self.grep_state)
        } else {
            self.slots
                .resolve_target_mut(Some(resolved_id))
                .ok()
                .map(|s| &mut s.grep_state)
        };
        if let Some(gs) = target_state {
            gs.query = query.to_string();
            gs.matches = result.matches.clone();
            gs.active_match_index = active_idx;
            gs.has_more_forward = more_fwd;
            gs.has_more_backward = more_bwd;
            gs.error = None;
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
                (slot.id, slot.path.clone(), slot.read_handle(), slot.file_size())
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

    /// Runs a resumable multi-slot streaming search over `scope` without mutating
    /// Focus Slot selection or overwriting the Focus Slot's `grep_state`.
    pub fn stream_search_slots(
        &mut self,
        scope: SearchScope,
        query: &str,
        query_mode: QueryMode,
        resume_slot_id: Option<SlotId>,
        start_offset: Option<u64>,
        direction: SearchDirection,
        budget: SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<CrossSlotSearchResult> {
        let targets = self.prepare_cross_slot_targets(&scope)?;
        crate::cross_slot::stream_search_slots(
            &targets,
            query,
            query_mode,
            resume_slot_id,
            start_offset,
            direction,
            budget,
            cancel_token,
            on_progress,
        )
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
        self.compare_state = Some(CompareState {
            slot_a,
            slot_b,
            diffs: result.diffs.clone(),
            active_diff_index: (!result.diffs.is_empty()).then_some(0),
            next_offset_a: result.next_offset_a,
            next_offset_b: result.next_offset_b,
            remaining_len_a: result.remaining_len_a,
            remaining_len_b: result.remaining_len_b,
            tail_a_bytes: result.tail_a_bytes,
            tail_b_bytes: result.tail_b_bytes,
            done: result.done,
            equal: result.equal,
        });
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
            return Ok(None);
        }
        let len = cs.diffs.len();
        let next_idx = match cs.active_diff_index {
            None => 0,
            Some(i) if forward => (i + 1) % len,
            Some(0) => len - 1,
            Some(i) => i - 1,
        };
        cs.active_diff_index = Some(next_idx);
        let run = &cs.diffs[next_idx];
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
        Ok(Some((target_slot, self.cursor_offset)))
    }
}
