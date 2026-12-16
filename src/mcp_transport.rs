//! Bounded JSON-RPC stdio framing and thread-safe active-request cancellation tracking
//! for the MCP server (`src/mcp.rs`).

use std::collections::VecDeque;
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::config::{
    DEFAULT_MCP_MAX_PENDING_CANCELS, MAX_MCP_LINE_BYTES, MAX_MCP_REQUEST_ID_STR_LEN,
};

pub(crate) fn is_valid_rpc_token(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Number(_) => true,
        serde_json::Value::String(s) => !s.is_empty() && s.len() <= MAX_MCP_REQUEST_ID_STR_LEN,
        _ => false,
    }
}

#[derive(Debug, Default)]
struct CancelRegistryState {
    active: Option<(serde_json::Value, Arc<AtomicBool>)>,
    pending_cancels: VecDeque<serde_json::Value>,
    recently_completed: VecDeque<serde_json::Value>,
}

/// Thread-safe registry mapping the active MCP JSON-RPC request ID to its cancellation
/// flag, shared between the `run_stdio` reader thread and synchronous tool execution.
#[derive(Debug, Default)]
pub struct ActiveCancelTracker {
    state: Mutex<CancelRegistryState>,
}

impl ActiveCancelTracker {
    pub(crate) fn begin(&self, request_id: serde_json::Value) -> Arc<AtomicBool> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let valid = is_valid_rpc_token(&request_id);
        let pre_cancelled = if valid {
            if let Some(pos) = guard.recently_completed.iter().position(|id| id == &request_id) {
                guard.recently_completed.remove(pos);
            }
            if let Some(pos) = guard.pending_cancels.iter().position(|id| id == &request_id) {
                guard.pending_cancels.remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        let token = Arc::new(AtomicBool::new(pre_cancelled));
        guard.active = Some((request_id, Arc::clone(&token)));
        token
    }

    pub(crate) fn cancel(&self, request_id: &serde_json::Value) -> bool {
        if !is_valid_rpc_token(request_id) {
            return false;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref active_id, ref token)) = guard.active {
            if active_id == request_id {
                token.store(true, Ordering::Release);
                return true;
            }
        }
        // Ignore late cancellation notifications for recently completed requests so they
        // never poison `pending_cancels` if the client reuses IDs later.
        if guard.recently_completed.iter().any(|id| id == request_id) {
            return false;
        }
        if !guard.pending_cancels.iter().any(|id| id == request_id) {
            if guard.pending_cancels.len() >= DEFAULT_MCP_MAX_PENDING_CANCELS {
                guard.pending_cancels.pop_front();
            }
            guard.pending_cancels.push_back(request_id.clone());
        }
        false
    }

    /// Cancels whichever request is currently active (e.g. on `BrokenPipe` stdout failure).
    pub(crate) fn cancel_active(&self) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, ref token)) = guard.active {
            token.store(true, Ordering::Release);
        }
    }

    pub(crate) fn finish(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((completed_id, _)) = guard.active.take() {
            if is_valid_rpc_token(&completed_id) {
                if guard.recently_completed.len() >= DEFAULT_MCP_MAX_PENDING_CANCELS {
                    guard.recently_completed.pop_front();
                }
                guard.recently_completed.push_back(completed_id);
            }
        }
    }
}

pub(crate) struct CancelScopeGuard {
    pub(crate) tracker: Arc<ActiveCancelTracker>,
}

impl Drop for CancelScopeGuard {
    fn drop(&mut self) {
        self.tracker.finish();
    }
}

pub(crate) fn try_intercept_cancel_notification(
    line: &str,
    tracker: &ActiveCancelTracker,
) -> bool {
    // Match `cancelled` rather than `notifications/cancelled` so RFC-8259 escaped slashes
    // (`notifications\/cancelled` or `\u002f`) are still intercepted.
    if !line.contains("cancelled") {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
        return false;
    };
    if val.get("id").is_some() {
        return false;
    }
    if val.get("method").and_then(|v| v.as_str()) != Some("notifications/cancelled") {
        return false;
    }
    if let Some(req_id) = val.get("params").and_then(|p| p.get("requestId")) {
        tracker.cancel(req_id);
    }
    true
}

pub(crate) enum StdinFrame {
    Line(String),
    ParseError(String),
    IoError(std::io::Error),
}

pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<Result<String, String>>> {
    let mut buf = Vec::new();
    let mut saw_any = false;
    let mut oversized = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let (take, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if !oversized {
            if buf.len().saturating_add(take) > max_bytes {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(take);
        if found_newline {
            break;
        }
    }

    if !saw_any {
        return Ok(None);
    }
    if oversized {
        return Ok(Some(Err(format!(
            "Request line exceeds maximum size of {} bytes",
            max_bytes
        ))));
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    match String::from_utf8(buf) {
        Ok(line) => Ok(Some(Ok(line))),
        Err(_) => Ok(Some(Err(
            "Invalid UTF-8 in JSON-RPC request line".to_string(),
        ))),
    }
}

pub(crate) fn spawn_stdio_reader<R: BufRead + Send + 'static>(
    mut reader: R,
    tracker: Arc<ActiveCancelTracker>,
    tx: SyncSender<StdinFrame>,
) -> JoinHandle<()> {
    std::thread::spawn(move || loop {
        match read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES) {
            Ok(Some(Ok(line))) => {
                if try_intercept_cancel_notification(&line, &tracker) {
                    continue;
                }
                if tx.send(StdinFrame::Line(line)).is_err() {
                    break;
                }
            }
            Ok(Some(Err(parse_msg))) => {
                if tx.send(StdinFrame::ParseError(parse_msg)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = tx.send(StdinFrame::IoError(err));
                break;
            }
        }
    })
}
