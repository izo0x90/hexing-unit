//! Cross-slot streaming search and binary diff MCP tool handlers on [`McpServer`].

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{DEFAULT_MCP_PROGRESS_INTERVAL_MS, MAX_MCP_BUFFERED_PROGRESS};
use crate::cross_slot::SearchScope;
use crate::mcp::{McpError, McpServer};
use crate::mcp_schemas::{
    parse_compare_slots_args, parse_search_tool_args, ParsedSearchToolArgs,
};
use crate::mcp_toon::{
    encode_dto_toon, CrossSlotMatchRowDto, CrossSlotSearchDto, DiffRowDto, SearchMatchRowDto,
    StreamDiffDto, StreamSearchDto,
};
use crate::search_stream::SearchDirection;
use crate::toon::encode_hex_lower;

fn make_progress_notification(
    ptok: &serde_json::Value,
    progress: u64,
    total: u64,
) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {
            "progressToken": ptok,
            "progress": progress,
            "total": total,
        }
    })
}

fn run_with_mcp_progress<T, F>(
    progress_token: Option<&serde_json::Value>,
    mut live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    pending_notifications: &mut Vec<serde_json::Value>,
    run: F,
) -> Result<T, McpError>
where
    F: FnOnce(Option<&mut dyn FnMut(u64, u64)>) -> Result<T, McpError>,
{
    let Some(ptok) = progress_token else {
        return run(None);
    };
    let mut buffered: Vec<serde_json::Value> = Vec::new();
    let min_interval = Duration::from_millis(DEFAULT_MCP_PROGRESS_INTERVAL_MS);
    let mut last_emit: Option<Instant> = None;
    let mut last_progress: u64 = 0;

    let mut progress_cb = |progress: u64, total: u64| {
        let now = Instant::now();
        let is_first = last_emit.is_none();
        let is_final = progress >= total && progress > last_progress;
        let interval_ok = last_emit.is_some_and(|t| now.duration_since(t) >= min_interval);
        if !(is_first || is_final || interval_ok) {
            return;
        }
        last_emit = Some(now);
        last_progress = progress;
        let notif = make_progress_notification(ptok, progress, total);
        if let Some(emit) = live_emit.as_deref_mut() {
            emit(notif);
        } else if buffered.len() < MAX_MCP_BUFFERED_PROGRESS {
            buffered.push(notif);
        } else if is_final {
            if let Some(last) = buffered.last_mut() {
                *last = notif;
            }
        }
    };

    let result = run(Some(&mut progress_cb));
    pending_notifications.extend(buffered);
    result
}

impl McpServer {
    fn resolve_single_slot_start(
        &mut self,
        parsed: &ParsedSearchToolArgs,
    ) -> Result<(crate::slots::SlotId, u64), McpError> {
        let focus_id = self.engine.slots.focus_id();
        let (resolved_id, file_size, slot_cursor) = {
            let slot = self
                .engine
                .slots
                .resolve_target_mut(parsed.slot_id)
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
            let _ = slot.check_freshness();
            (slot.id, slot.file_size(), slot.cursor_offset)
        };
        if Some(resolved_id) == focus_id {
            if file_size == 0 {
                self.engine.cursor_offset = 0;
            } else if self.engine.cursor_offset >= file_size {
                self.engine.cursor_offset = file_size.saturating_sub(1);
            }
        }
        let start_offset = match parsed.start_offset {
            Some(start) => start,
            None if parsed.from_cursor && parsed.end_offset.is_none() => {
                if Some(resolved_id) == focus_id {
                    self.engine.cursor_offset
                } else {
                    slot_cursor
                }
            }
            None => match parsed.direction {
                SearchDirection::Forward => 0,
                SearchDirection::Backward => file_size,
            },
        };
        if let Some(end) = parsed.end_offset {
            if parsed.direction == SearchDirection::Backward && end > start_offset {
                return Err(McpError::InvalidArgs(format!(
                    "Inverted backward search range: resolved start_offset={} < end_offset={}",
                    start_offset, end
                )));
            }
        }
        Ok((resolved_id, start_offset))
    }

    fn run_single_slot_search(
        &mut self,
        parsed: &ParsedSearchToolArgs,
        token: &Arc<AtomicBool>,
        progress_token: Option<&serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<StreamSearchDto, McpError> {
        let (resolved_id, start_offset) = self.resolve_single_slot_start(parsed)?;
        let engine = &mut self.engine;
        let pending = &mut self.pending_notifications;
        let result = run_with_mcp_progress(progress_token, live_emit, pending, |cb| {
            engine
                .stream_search_slot_range(
                    Some(resolved_id),
                    &parsed.query,
                    parsed.query_options,
                    start_offset,
                    parsed.end_offset,
                    parsed.direction,
                    parsed.budget,
                    token,
                    cb,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))
        })?;
        let matches = result
            .matches
            .iter()
            .map(|m| SearchMatchRowDto {
                offset: m.start,
                length: m.end.saturating_sub(m.start),
                end: m.end,
            })
            .collect::<Vec<_>>();
        Ok(StreamSearchDto {
            slot_id: resolved_id.to_string(),
            query: parsed.query.clone(),
            mode: parsed.mode.clone(),
            direction: result.direction.as_str().to_string(),
            start_offset: result.start_offset,
            scanned_from: result.scanned_from,
            scanned_to: result.scanned_to,
            next_offset: result.next_offset,
            stop_reason: result.stop_reason.as_str().to_string(),
            done: result.done,
            match_count: matches.len(),
            truncated: !result.done,
            matches,
        })
    }

    fn run_multi_slot_search(
        &mut self,
        parsed: ParsedSearchToolArgs,
        token: &Arc<AtomicBool>,
        progress_token: Option<&serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<CrossSlotSearchDto, McpError> {
        let scope_name = parsed.scope.as_str().to_string();
        let engine = &mut self.engine;
        let pending = &mut self.pending_notifications;
        let result = run_with_mcp_progress(progress_token, live_emit, pending, |cb| {
            engine
                .stream_search_slots(
                    parsed.scope,
                    &parsed.query,
                    parsed.query_options,
                    parsed.resume_slot_id,
                    parsed.start_offset,
                    parsed.direction,
                    parsed.budget,
                    token,
                    cb,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))
        })?;
        let matches = result
            .matches
            .iter()
            .map(|m| CrossSlotMatchRowDto {
                slot_id: m.slot_id.to_string(),
                offset: m.matched.start,
                length: m.matched.end.saturating_sub(m.matched.start),
                end: m.matched.end,
            })
            .collect::<Vec<_>>();
        let to_strs = |ids: &[crate::slots::SlotId]| ids.iter().map(|id| id.to_string()).collect();
        Ok(CrossSlotSearchDto {
            scope: scope_name,
            query: parsed.query,
            mode: parsed.mode,
            direction: result.direction.as_str().to_string(),
            slots_scanned: to_strs(&result.slots_scanned),
            slots_completed: to_strs(&result.slots_completed),
            slots_remaining: to_strs(&result.slots_remaining),
            next_slot_id: result.next_slot_id.map(|id| id.to_string()),
            next_offset: result.next_offset,
            bytes_scanned: result.bytes_scanned,
            stop_reason: result.stop_reason.as_str().to_string(),
            done: result.done,
            match_count: matches.len(),
            truncated: !result.done,
            matches,
        })
    }

    pub(crate) fn tool_search(
        &mut self,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_search_tool_args(&args, &self.mcp_config)?;
        let token = cancel_token.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let include_structured = self.supports_structured_content();
        if matches!(parsed.scope, SearchScope::FocusSlot) {
            let dto = self.run_single_slot_search(
                &parsed,
                &token,
                progress_token.as_ref(),
                live_emit,
            )?;
            Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
        } else {
            let dto = self.run_multi_slot_search(
                parsed,
                &token,
                progress_token.as_ref(),
                live_emit,
            )?;
            Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
        }
    }

    pub(crate) fn tool_compare_slots(
        &mut self,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_compare_slots_args(&args, &self.mcp_config)?;
        let token = cancel_token.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let engine = &mut self.engine;
        let pending = &mut self.pending_notifications;
        let result = run_with_mcp_progress(progress_token.as_ref(), live_emit, pending, |cb| {
            engine
                .compare_slots(
                    parsed.slot_a,
                    parsed.offset_a,
                    parsed.len_a,
                    parsed.slot_b,
                    parsed.offset_b,
                    parsed.len_b,
                    parsed.budget,
                    &token,
                    cb,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))
        })?;
        let diffs = result
            .diffs
            .iter()
            .map(|d| DiffRowDto {
                offset_a: d.offset_a,
                offset_b: d.offset_b,
                length: d.len,
                hex_a: encode_hex_lower(&d.preview_a),
                hex_b: encode_hex_lower(&d.preview_b),
            })
            .collect::<Vec<_>>();
        let dto = StreamDiffDto {
            slot_a: parsed.slot_a.to_string(),
            slot_b: parsed.slot_b.to_string(),
            file_size_a: result.file_size_a,
            file_size_b: result.file_size_b,
            start_offset_a: result.start_offset_a,
            start_offset_b: result.start_offset_b,
            bytes_compared: result.bytes_compared,
            next_offset_a: result.next_offset_a,
            next_offset_b: result.next_offset_b,
            remaining_len_a: result.remaining_len_a,
            remaining_len_b: result.remaining_len_b,
            tail_a_bytes: result.tail_a_bytes,
            tail_b_bytes: result.tail_b_bytes,
            equal: result.equal,
            open_run_split: result.open_run_split,
            stop_reason: result.stop_reason.as_str().to_string(),
            done: result.done,
            diff_count: diffs.len(),
            diffs,
        };
        let include_structured = self.supports_structured_content();
        Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
    }
}
