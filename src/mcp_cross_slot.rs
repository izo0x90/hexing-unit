//! Cross-slot streaming search and binary diff MCP tool handlers on [`McpServer`].

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{DEFAULT_MCP_PROGRESS_INTERVAL_MS, MAX_MCP_BUFFERED_PROGRESS};
use crate::cross_slot::SearchScope;
use crate::mcp::{McpError, McpServer};
use crate::mcp_schemas::{
    format_cross_slot_search_output, format_mcp_value_result, format_stream_diff_output,
    format_stream_search_output, parse_compare_slots_args, parse_search_tool_args,
    ParsedSearchToolArgs,
};
use crate::search_stream::SearchDirection;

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
        let start_offset = match (parsed.start_offset, parsed.end_offset) {
            (Some(start), _) => start,
            (None, Some(_)) => match parsed.direction {
                SearchDirection::Forward => 0,
                SearchDirection::Backward => file_size,
            },
            (None, None) => {
                if Some(resolved_id) == focus_id {
                    self.engine.cursor_offset
                } else {
                    slot_cursor
                }
            }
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
    ) -> Result<serde_json::Value, McpError> {
        let (resolved_id, start_offset) = self.resolve_single_slot_start(parsed)?;
        let engine = &mut self.engine;
        let pending = &mut self.pending_notifications;
        let result = run_with_mcp_progress(progress_token, live_emit, pending, |cb| {
            engine
                .stream_search_slot_range(
                    Some(resolved_id),
                    &parsed.query,
                    parsed.query_mode,
                    start_offset,
                    parsed.end_offset,
                    parsed.direction,
                    parsed.budget,
                    token,
                    cb,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))
        })?;
        Ok(format_stream_search_output(
            resolved_id,
            &parsed.query,
            &parsed.mode,
            &result,
        ))
    }

    fn run_multi_slot_search(
        &mut self,
        parsed: ParsedSearchToolArgs,
        token: &Arc<AtomicBool>,
        progress_token: Option<&serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let scope_name = parsed.scope.as_str();
        let engine = &mut self.engine;
        let pending = &mut self.pending_notifications;
        let result = run_with_mcp_progress(progress_token, live_emit, pending, |cb| {
            engine
                .stream_search_slots(
                    parsed.scope,
                    &parsed.query,
                    parsed.query_mode,
                    parsed.resume_slot_id,
                    parsed.start_offset,
                    parsed.direction,
                    parsed.budget,
                    token,
                    cb,
                )
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))
        })?;
        Ok(format_cross_slot_search_output(
            scope_name,
            &parsed.query,
            &parsed.mode,
            &result,
        ))
    }

    pub(crate) fn tool_search(
        &mut self,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_search_tool_args(&args)?;
        let token = cancel_token.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let data = if matches!(parsed.scope, SearchScope::FocusSlot) {
            self.run_single_slot_search(&parsed, &token, progress_token.as_ref(), live_emit)?
        } else {
            self.run_multi_slot_search(parsed, &token, progress_token.as_ref(), live_emit)?
        };
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(
            data,
            &mut self.toon_buf,
            include_structured,
        ))
    }

    pub(crate) fn tool_compare_slots(
        &mut self,
        args: serde_json::Value,
        cancel_token: Option<Arc<AtomicBool>>,
        progress_token: Option<serde_json::Value>,
        live_emit: Option<&mut dyn FnMut(serde_json::Value)>,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_compare_slots_args(&args)?;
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
        let data = format_stream_diff_output(parsed.slot_a, parsed.slot_b, &result);
        let include_structured = self.supports_structured_content();
        Ok(format_mcp_value_result(
            data,
            &mut self.toon_buf,
            include_structured,
        ))
    }
}
