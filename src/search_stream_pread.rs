//! `PagedPread` streaming carry-window path for [`crate::search_stream`].

use std::sync::atomic::Ordering;

use crate::backing::BackingReadHandle;
use crate::search_stream::{
    apply_backward_outcome, apply_forward_outcome, ScanContext, ScanState, SearchBudget,
    SearchDirection, SearchScratch, SearchStopReason,
};
use crate::{os_io, Result};

/// Reusable single-buffer forward carry window for Path 2 (`PagedPread`).
/// Constructed fresh per slot with `valid_len = 0` so bytes never leak across slots.
struct CarryWindow<'a> {
    buf: &'a mut [u8],
    file_start: u64,
    valid_len: usize,
    eff_overlap: usize,
}

impl<'a> CarryWindow<'a> {
    fn new(buf: &'a mut [u8], eff_overlap: usize) -> Self {
        Self {
            buf,
            file_start: 0,
            valid_len: 0,
            eff_overlap,
        }
    }

    fn fill_range(
        &mut self,
        handle: &BackingReadHandle,
        want_start: u64,
        want_end: u64,
    ) -> Result<(usize, bool)> {
        let want_len = (want_end.saturating_sub(want_start) as usize).min(self.buf.len());
        let old_end = self.file_start.saturating_add(self.valid_len as u64);

        let reuse = if self.valid_len > 0 && want_start >= self.file_start && want_start < old_end {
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

fn compute_pread_buf_sizing(
    file_len: u64,
    span_len: u64,
    budget: SearchBudget,
) -> (usize, usize) {
    let span = span_len.max(1).min(file_len.max(1));
    let max_step = if budget.max_scan_bytes > 0 {
        (budget.chunk_bytes as u64)
            .min(budget.max_scan_bytes)
            .min(span) as usize
    } else {
        (budget.chunk_bytes as u64).min(span) as usize
    };
    let page = os_io::page_size();
    let eff_overlap = if max_step >= page && budget.overlap_bytes > 0 {
        budget.overlap_bytes.div_ceil(page).saturating_mul(page)
    } else {
        budget.overlap_bytes
    };
    let buf_cap = max_step
        .saturating_add(eff_overlap)
        .saturating_add(1)
        .min((file_len.min(usize::MAX as u64) as usize).max(1))
        .max(1);
    (buf_cap, eff_overlap)
}

struct PreadAdviseGuard {
    handle: BackingReadHandle,
    offset: u64,
    len: u64,
}

impl PreadAdviseGuard {
    fn enter(handle: &BackingReadHandle, offset: u64, len: u64) -> Self {
        if len > 0 {
            handle.advise_sequential_range(offset, len);
        }
        Self {
            handle: handle.clone(),
            offset,
            len,
        }
    }
}

impl Drop for PreadAdviseGuard {
    fn drop(&mut self) {
        if self.len > 0 {
            self.handle.advise_normal_range(self.offset, self.len);
        }
    }
}

pub(crate) fn scan_pread_stream_path(
    handle: &mut BackingReadHandle,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
    scratch: Option<&mut SearchScratch>,
) -> Result<SearchStopReason> {
    let file_len = handle.file_size();
    state.effective_file_len = file_len;
    if ctx.direction == SearchDirection::Backward {
        state.cursor = state.cursor.min(file_len).max(state.eff_min());
    }

    let advise_len = if ctx.direction == SearchDirection::Forward {
        let raw = state.eff_end().saturating_sub(state.cursor);
        if ctx.budget.max_scan_bytes > 0 {
            raw.min(ctx.budget.max_scan_bytes)
        } else {
            raw
        }
    } else {
        0
    };
    let _advise = PreadAdviseGuard::enter(handle, state.cursor, advise_len);

    let span_len = match ctx.direction {
        SearchDirection::Forward => state.eff_end().saturating_sub(state.cursor),
        SearchDirection::Backward => state.cursor.saturating_sub(state.eff_min()),
    };
    let (buf_cap, eff_overlap) = compute_pread_buf_sizing(file_len, span_len, ctx.budget);

    let mut local_scratch = SearchScratch::new();
    let buf_slice = match scratch {
        Some(ext) => ext.acquire_slice(buf_cap)?,
        None => local_scratch.acquire_slice(buf_cap)?,
    };
    let mut carry = CarryWindow::new(buf_slice, eff_overlap);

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
    eff_end: u64,
    rem: u64,
    carry: &CarryWindow<'_>,
    budget: SearchBudget,
) -> (u64, u64, u64) {
    let ctx_start = old_cursor.saturating_sub(1);
    let max_body = carry
        .buf
        .len()
        .saturating_sub((old_cursor - ctx_start) as usize);
    let step_cap = (budget.chunk_bytes as u64)
        .min(rem)
        .min(max_body as u64)
        .max(1);
    let accept_end = old_cursor.saturating_add(step_cap).min(eff_end);
    let max_read_end = ctx_start.saturating_add(carry.buf.len() as u64);
    let read_end = if accept_end >= eff_end {
        eff_end
    } else {
        accept_end
            .saturating_add(carry.eff_overlap as u64)
            .min(eff_end)
            .min(max_read_end)
    };
    (ctx_start, accept_end, read_end)
}

fn handle_backward_truncation(
    handle: &mut BackingReadHandle,
    state: &mut ScanState,
) -> Option<SearchStopReason> {
    let new_len = handle.refresh_file_size().unwrap_or(0);
    state.effective_file_len = new_len;
    let eff_min = state.eff_min();
    if new_len <= eff_min {
        state.cursor = eff_min;
        if state.bytes_scanned == 0 {
            state.scanned_from = eff_min;
            state.scanned_to = new_len;
        }
        return Some(SearchStopReason::Bof);
    }
    if new_len < state.cursor {
        state.cursor = new_len;
        if state.bytes_scanned == 0 {
            state.scanned_from = new_len;
            state.scanned_to = new_len;
        }
        return None;
    }
    Some(SearchStopReason::Bof)
}

fn step_pread_forward(
    handle: &BackingReadHandle,
    carry: &mut CarryWindow<'_>,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<Option<SearchStopReason>> {
    let eff_end = state.eff_end();
    if state.cursor >= eff_end {
        return Ok(Some(SearchStopReason::Eof));
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Ok(Some(SearchStopReason::Budget));
    }

    let old_cursor = state.cursor;
    let (ctx_start, accept_end, read_end) =
        compute_pread_forward_window(old_cursor, eff_end, rem, carry, ctx.budget);

    let (valid_len, short_read) = carry.fill_range(handle, ctx_start, read_end)?;
    let actual_end = ctx_start.saturating_add(valid_len as u64);
    if valid_len == 0 || actual_end <= old_cursor {
        state.effective_file_len = actual_end;
        return Ok(Some(SearchStopReason::Eof));
    }

    let eff_limit = if short_read {
        state.effective_file_len = actual_end;
        actual_end.min(state.range_max)
    } else {
        eff_end
    };
    let eff_accept = accept_end.min(actual_end).min(eff_limit);

    let outcome = ctx.scan_chunk(
        &carry.buf[..valid_len],
        ctx_start,
        old_cursor,
        eff_accept,
        state,
    );
    let stop = apply_forward_outcome(ctx, state, eff_accept, eff_limit, outcome);
    if state.cursor > old_cursor {
        handle.drop_page_cache_range(old_cursor, state.cursor.saturating_sub(old_cursor));
    }
    Ok(stop)
}

fn compute_pread_backward_window(
    old_cursor: u64,
    eff_min: u64,
    file_len: u64,
    bwd_read_cap: Option<u64>,
    rem: u64,
    buf_len: usize,
    budget: SearchBudget,
) -> (u64, u64, usize) {
    let end_limit = bwd_read_cap.map_or(file_len, |cap| file_len.min(cap).max(old_cursor));
    let avail = old_cursor.saturating_sub(eff_min);
    let actual_overlap = end_limit
        .saturating_sub(old_cursor)
        .min(budget.overlap_bytes as u64) as usize;
    let max_step = buf_len
        .saturating_sub(actual_overlap)
        .saturating_sub(1)
        .max(1) as u64;
    let step = (budget.chunk_bytes as u64)
        .min(rem)
        .min(avail)
        .min(max_step)
        .max(1);
    let chunk_start = old_cursor.saturating_sub(step).max(eff_min);
    let ctx_start = chunk_start.saturating_sub(1);
    let read_end = if old_cursor >= end_limit {
        end_limit
    } else {
        old_cursor
            .saturating_add(budget.overlap_bytes as u64)
            .min(end_limit)
    };
    let want_len = (read_end.saturating_sub(ctx_start) as usize).min(buf_len);
    (chunk_start, ctx_start, want_len)
}

fn step_pread_backward(
    handle: &mut BackingReadHandle,
    carry: &mut CarryWindow<'_>,
    ctx: &mut ScanContext<'_, '_>,
    state: &mut ScanState,
) -> Result<Option<SearchStopReason>> {
    let file_len = state.effective_file_len;
    let eff_min = state.eff_min();
    if state.cursor <= eff_min {
        return Ok(Some(SearchStopReason::Bof));
    }
    let rem = state.bytes_remaining_in_budget(ctx.budget);
    if rem == 0 {
        return Ok(Some(SearchStopReason::Budget));
    }

    let old_cursor = state.cursor;
    let (chunk_start, ctx_start, want_len) = compute_pread_backward_window(
        old_cursor,
        eff_min,
        file_len,
        state.bwd_read_cap,
        rem,
        carry.buf.len(),
        ctx.budget,
    );
    let valid_len = handle.read_at(ctx_start, &mut carry.buf[..want_len])?;
    let actual_end = ctx_start.saturating_add(valid_len as u64);

    if valid_len == 0 || actual_end <= chunk_start {
        return Ok(handle_backward_truncation(handle, state));
    }
    if valid_len < want_len {
        state.effective_file_len = actual_end;
    }

    let eff_accept_max = old_cursor.min(actual_end);
    let outcome = ctx.scan_chunk(
        &carry.buf[..valid_len],
        ctx_start,
        chunk_start,
        eff_accept_max,
        state,
    );
    let stop = apply_backward_outcome(ctx, state, chunk_start, eff_min, outcome);
    let evict_start = chunk_start.saturating_add(ctx.budget.overlap_bytes as u64);
    if old_cursor > evict_start {
        handle.drop_page_cache_range(evict_start, old_cursor.saturating_sub(evict_start));
    }
    Ok(stop)
}
