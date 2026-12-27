//! Headless core primitives for match context chunking (`search(context_bytes)`),
//! bounded `read_context(offset, before_bytes, after_bytes)`, and per-slot
//! stateful search history ring buffers.

use std::collections::VecDeque;

use crate::backing::{BackingReadHandle, FreshnessStatus};
use crate::config::{
    BYTES_PER_MB, CLI_ASCII_PRINTABLE_MAX, CLI_ASCII_PRINTABLE_MIN, CLI_STREAM_CHUNK_BYTES,
};
use crate::search_stream::{SearchDirection, SearchStopReason};
use crate::slots::SlotId;
use crate::{Error, Result};

/// Maximum per-side context bytes attached to each hit in `search(context_bytes)`.
pub const MAX_SEARCH_CONTEXT_BYTES: usize = 512;
/// Maximum inline match bytes captured inside a `search` context window (prevents huge-regex OOM).
pub const MAX_SEARCH_CONTEXT_MATCH_BYTES: usize = 256;
/// Default `before_bytes` for `read_context` / CLI `context`.
pub const DEFAULT_READ_CONTEXT_BEFORE: usize = 64;
/// Default `after_bytes` for `read_context` / CLI `context`.
pub const DEFAULT_READ_CONTEXT_AFTER: usize = 64;
/// Maximum cumulative context buffer size for CLI buffered `toon`/`json` output when `--max-matches 0`.
pub const MAX_CLI_BUFFERED_CONTEXT_BYTES: usize = 16 * BYTES_PER_MB as usize;
/// Maximum retained search history entries per open slot.
pub const MAX_SEARCH_HISTORY_PER_SLOT: usize = 32;
/// Maximum recent search history entries embedded in `slot_info` / `file_info`.
pub const SLOT_INFO_SEARCH_HISTORY_LIMIT: usize = 8;
/// Maximum stored UTF-8 byte length of a query string inside search history.
pub const MAX_SEARCH_HISTORY_QUERY_BYTES: usize = 512;

const QUERY_TRUNCATE_SUFFIX: &str = "...";

/// Raw byte context slice captured around a single search match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchContext {
    pub ctx_start: u64,
    pub bytes: Vec<u8>,
}

/// Bounded context read anchored at `anchor_offset` with split before/after bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextReadResult {
    pub slot_id: Option<SlotId>,
    pub anchor_offset: u64,
    pub window_start: u64,
    pub window_end: u64,
    pub before_bytes: Vec<u8>,
    pub after_bytes: Vec<u8>,
    pub file_size: u64,
    pub bof: bool,
    pub eof: bool,
    pub stale: bool,
}

/// Single recorded search invocation on a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHistoryEntry {
    pub seq: u64,
    pub query: String,
    pub mode: String,
    pub direction: SearchDirection,
    pub start_offset: u64,
    pub next_offset: Option<u64>,
    pub match_count: usize,
    pub first_match_offset: Option<u64>,
    pub last_match_offset: Option<u64>,
    pub bytes_scanned: u64,
    pub stop_reason: SearchStopReason,
    pub done: bool,
}

/// Bounded per-slot ring buffer storing most-recent-first search history.
#[derive(Debug, Clone, Default)]
pub struct SearchHistory {
    next_seq: u64,
    entries: VecDeque<SearchHistoryEntry>,
}

impl SearchHistory {
    /// Records a new search invocation (most recent first), clamping query length and evicting
    /// oldest entries beyond [`MAX_SEARCH_HISTORY_PER_SLOT`].
    pub fn record(&mut self, mut entry: SearchHistoryEntry) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        entry.seq = self.next_seq;
        entry.query = clamp_history_query(&entry.query);
        self.entries.push_front(entry);
        while self.entries.len() > MAX_SEARCH_HISTORY_PER_SLOT {
            self.entries.pop_back();
        }
        self.next_seq
    }

    /// Returns total entries currently stored in the ring buffer.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if no search history entries have been recorded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns up to `limit` most-recent-first entries.
    pub fn recent(&self, limit: usize) -> Vec<SearchHistoryEntry> {
        self.entries.iter().take(limit).cloned().collect()
    }

    /// Returns deduplicated consecutive query strings (most recent first) for TUI recall.
    pub fn distinct_recent_queries(&self) -> Vec<String> {
        let mut out = Vec::new();
        for entry in &self.entries {
            if entry.query.is_empty() {
                continue;
            }
            if out.last().map(String::as_str) != Some(entry.query.as_str()) {
                out.push(entry.query.clone());
            }
        }
        out
    }

    /// Clears all stored entries and returns how many were removed.
    pub fn clear(&mut self) -> usize {
        let count = self.entries.len();
        self.entries.clear();
        count
    }
}

/// Safely clamps a query string to [`MAX_SEARCH_HISTORY_QUERY_BYTES`] on a UTF-8 char boundary.
pub fn clamp_history_query(raw: &str) -> String {
    if raw.len() <= MAX_SEARCH_HISTORY_QUERY_BYTES {
        return raw.to_string();
    }
    let budget = MAX_SEARCH_HISTORY_QUERY_BYTES.saturating_sub(QUERY_TRUNCATE_SUFFIX.len());
    let mut end = budget.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + QUERY_TRUNCATE_SUFFIX.len());
    out.push_str(&raw[..end]);
    out.push_str(QUERY_TRUNCATE_SUFFIX);
    out
}

/// Safe single-line printable ASCII preview (`0x20..=0x7e` else `.`), preventing
/// control-char, tab, newline, or Bidi leakage in TOON/CLI output.
pub fn printable_ascii_preview(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (CLI_ASCII_PRINTABLE_MIN..=CLI_ASCII_PRINTABLE_MAX).contains(&b) {
            out.push(b as char);
        } else {
            out.push('.');
        }
    }
    out
}

/// Computes `(ctx_start, desired_len)` for a match context window without relying on
/// a potentially stale `file_size` (zero unsigned-underflow risk on live truncation).
#[inline]
pub fn compute_match_context_window(
    match_start: u64,
    match_end: u64,
    context_bytes: usize,
) -> (u64, usize) {
    let ctx_cap = context_bytes.min(MAX_SEARCH_CONTEXT_BYTES) as u64;
    let ctx_start = match_start.saturating_sub(ctx_cap);
    let leading = match_start.saturating_sub(ctx_start);
    let capped_match = match_end
        .saturating_sub(match_start)
        .min(MAX_SEARCH_CONTEXT_MATCH_BYTES as u64);
    let desired = leading.saturating_add(capped_match).saturating_add(ctx_cap) as usize;
    (ctx_start, desired)
}

/// Fallibly allocates/resizes `buf` via `try_reserve_exact` and reads up to `desired_len`
/// bytes starting at `offset` through `handle.read_at_guarded` in bounded chunks.
pub fn read_handle_slice_into(
    handle: &BackingReadHandle,
    offset: u64,
    desired_len: usize,
    buf: &mut Vec<u8>,
) -> Result<usize> {
    buf.clear();
    if desired_len == 0 {
        return Ok(0);
    }
    if buf.capacity() < desired_len {
        let additional = desired_len.saturating_sub(buf.len());
        buf.try_reserve_exact(additional).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                format!("failed to allocate {} bytes for context read", desired_len),
            )
        })?;
    }
    buf.resize(desired_len, 0);
    let mut read_total = 0usize;
    while read_total < desired_len {
        let chunk_end = read_total
            .saturating_add(CLI_STREAM_CHUNK_BYTES)
            .min(desired_len);
        let got = handle.read_at_guarded(
            offset.saturating_add(read_total as u64),
            &mut buf[read_total..chunk_end],
        )?;
        if got == 0 {
            break;
        }
        read_total += got;
    }
    buf.truncate(read_total);
    Ok(read_total)
}

/// Extracts bounded raw context bytes around `(match_start, match_end)` from `handle`
/// reusing `scratch` to avoid repeated allocations across matches.
pub fn extract_match_context_from_handle(
    handle: &BackingReadHandle,
    match_start: u64,
    match_end: u64,
    context_bytes: usize,
    scratch: &mut Vec<u8>,
) -> Result<MatchContext> {
    let (ctx_start, desired_len) =
        compute_match_context_window(match_start, match_end, context_bytes);
    let got = read_handle_slice_into(handle, ctx_start, desired_len, scratch)?;
    Ok(MatchContext {
        ctx_start,
        bytes: scratch[..got].to_vec(),
    })
}

/// Validates `(before_bytes, after_bytes)` against `max_read_bytes` before any allocation.
pub fn validate_read_context_bounds(
    before_bytes: u64,
    after_bytes: u64,
    max_read_bytes: usize,
) -> Result<(usize, usize)> {
    let before = usize::try_from(before_bytes).map_err(|_| {
        Error::InvalidOperation(format!(
            "before_bytes {} exceeds max_read_bytes limit {}",
            before_bytes, max_read_bytes
        ))
    })?;
    let after = usize::try_from(after_bytes).map_err(|_| {
        Error::InvalidOperation(format!(
            "after_bytes {} exceeds max_read_bytes limit {}",
            after_bytes, max_read_bytes
        ))
    })?;
    let total = before.checked_add(after).ok_or_else(|| {
        Error::InvalidOperation(format!(
            "before_bytes + after_bytes exceeds max_read_bytes limit {}",
            max_read_bytes
        ))
    })?;
    if total > max_read_bytes {
        return Err(Error::InvalidOperation(format!(
            "Requested context bytes ({} + {} = {}) exceeds max_read_bytes limit {}",
            before, after, total, max_read_bytes
        )));
    }
    Ok((before, after))
}

/// Reads a bounded context window around `anchor_offset` directly from a [`BackingReadHandle`]
/// (used by CLI `context` subcommand) with SIGBUS safety, staleness propagation, and exact
/// `window_end == window_start + before.len() + after.len()` invariant on live truncation.
pub fn read_context_from_handle(
    handle: &mut BackingReadHandle,
    anchor_offset: u64,
    before_bytes: u64,
    after_bytes: u64,
    max_read_bytes: usize,
) -> Result<ContextReadResult> {
    let (before, after) = validate_read_context_bounds(before_bytes, after_bytes, max_read_bytes)?;
    let freshness = handle.guard_before_read()?;
    let mut stale = freshness != FreshnessStatus::Fresh;
    let file_size = handle.file_size();
    if anchor_offset > file_size {
        return Ok(ContextReadResult {
            slot_id: None,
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
    let mut buf = Vec::new();
    let got = read_handle_slice_into(handle, window_start, desired_len, &mut buf)?;
    if got < desired_len {
        let _ = handle.refresh_file_size();
        stale = true;
    }
    if let Ok(post) = handle.guard_before_read() {
        stale = stale || post != FreshnessStatus::Fresh;
    }
    let updated_size = handle.file_size();
    split_context_read(
        None,
        anchor_offset,
        window_start,
        desired_len,
        buf,
        updated_size,
        stale,
    )
}

/// Splits owned raw bytes read from `[window_start, window_start + bytes.len())` into exact
/// `before_bytes` and `after_bytes` around `anchor_offset`, reusing `bytes` for `before_bytes`
/// and fallibly reserving `after_bytes` via `try_reserve_exact`.
pub fn split_context_read(
    slot_id: Option<SlotId>,
    anchor_offset: u64,
    window_start: u64,
    desired_len: usize,
    mut bytes: Vec<u8>,
    updated_file_size: u64,
    stale: bool,
) -> Result<ContextReadResult> {
    let total_len = bytes.len();
    let actual_end = window_start.saturating_add(total_len as u64);
    let split = anchor_offset
        .saturating_sub(window_start)
        .min(total_len as u64) as usize;
    let eof = actual_end >= updated_file_size || total_len < desired_len;
    let after_len = total_len.saturating_sub(split);
    let mut after_bytes = Vec::new();
    if after_len > 0 {
        after_bytes.try_reserve_exact(after_len).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                format!("failed to allocate {} bytes for context suffix", after_len),
            )
        })?;
        after_bytes.extend_from_slice(&bytes[split..]);
    }
    bytes.truncate(split);
    Ok(ContextReadResult {
        slot_id,
        anchor_offset,
        window_start,
        window_end: actual_end,
        before_bytes: bytes,
        after_bytes,
        file_size: updated_file_size,
        bof: window_start == 0,
        eof,
        stale,
    })
}
