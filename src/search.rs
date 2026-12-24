

use regex_syntax::ast::{Ast, Error as AstError, Flag, FlagsItemKind, GroupKind, Visitor};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub file_path: PathBuf,
    pub start: u64,
    pub end: u64,
    pub preview: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct QueryFlagsTracker {
    pub has_case_insensitive: bool,
    pub has_multiline: bool,
    pub has_dot_all: bool,
    pub has_ignore_whitespace: bool,
    pub has_unicode: bool,
    pub has_negations: bool,
}

impl Visitor for QueryFlagsTracker {
    type Output = Self;
    type Err = AstError;

    fn finish(self) -> Result<Self::Output, Self::Err> {
        Ok(self)
    }

    fn visit_pre(&mut self, ast: &Ast) -> Result<(), Self::Err> {
        let mut process_flags = |items: &[regex_syntax::ast::FlagsItem]| {
            for item in items {
                match item.kind {
                    FlagsItemKind::Negation => {
                        self.has_negations = true;
                    }
                    FlagsItemKind::Flag(flag) => match flag {
                        Flag::CaseInsensitive => self.has_case_insensitive = true,
                        Flag::MultiLine => self.has_multiline = true,
                        Flag::DotMatchesNewLine => self.has_dot_all = true,
                        Flag::IgnoreWhitespace => self.has_ignore_whitespace = true,
                        Flag::Unicode => self.has_unicode = true,
                        _ => {}
                    },
                }
            }
        };

        match ast {
            Ast::Flags(flags) => process_flags(&flags.flags.items),
            Ast::Group(group) => {
                if let GroupKind::NonCapturing(ref flags) = group.kind {
                    process_flags(&flags.items);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Explicit query interpretation mode for [`ParsedSearchQuery::parse_with_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryMode {
    /// TUI auto-detection: space-separated hex pairs or `\xNN` trigger raw-byte hex mode.
    #[default]
    Auto,
    /// Strictly text/regex mode (never hijacked into hex byte mode).
    Text,
    /// Strictly raw hex byte sequence (`"DE AD"`, `"DEAD"`, `"0xDE 0xAD"`).
    Hex,
}

/// Validates and normalizes a strict hex query into space-separated lowercase byte pairs.
/// Rejects bare `"0x"`, non-hex characters, and odd-nibble tokens (e.g. `"0x1 0x2"`, `"A B"`).
pub fn normalize_hex_query(raw: &str) -> crate::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(crate::Error::InvalidOperation(
            "Hex query cannot be empty".to_string(),
        ));
    }
    let preprocessed = trimmed.replace(r"\x", " ").replace(r"\X", " ");
    let mut digits = String::with_capacity(preprocessed.len());
    for token in preprocessed.split(|c: char| c.is_whitespace() || c == ':' || c == ',') {
        if token.is_empty() {
            continue;
        }
        let stripped = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if stripped.is_empty() || !stripped.len().is_multiple_of(2) {
            return Err(crate::Error::InvalidOperation(format!(
                "Hex token '{}' must contain a non-empty even number of hex digits",
                token
            )));
        }
        for ch in stripped.chars() {
            if !ch.is_ascii_hexdigit() {
                return Err(crate::Error::InvalidOperation(format!(
                    "Invalid hex character '{}' in query",
                    ch
                )));
            }
            digits.push(ch.to_ascii_lowercase());
        }
    }
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(crate::Error::InvalidOperation(
            "Hex query must contain an even number of hex digits".to_string(),
        ));
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / 2);
    for (idx, chunk) in digits.as_bytes().chunks(2).enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push(chunk[0] as char);
        out.push(chunk[1] as char);
    }
    Ok(out)
}

fn compile_byte_literal_regex(bytes: &[u8]) -> crate::Result<regex::bytes::Regex> {
    let mut pattern = String::from("(?-u)");
    for &byte in bytes {
        pattern.push_str(&format!("\\x{:02x}", byte));
    }
    Ok(regex::bytes::Regex::new(&pattern)?)
}

/// Unified search query compilation options shared by CLI, MCP, and TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchQueryOptions {
    pub mode: QueryMode,
    /// When true, treats `query` as a fixed literal string (`regex::escape`) and
    /// NEVER strips inline `\c`/`\C` modifiers (preserving paths like `C:\code`).
    pub literal: bool,
    /// Explicit case-insensitivity override. When `None`, falls back to Vim-style
    /// smartcase (or `\c`/`\C` suffix in non-literal mode).
    pub case_insensitive: Option<bool>,
}

impl From<QueryMode> for SearchQueryOptions {
    fn from(mode: QueryMode) -> Self {
        Self {
            mode,
            literal: false,
            case_insensitive: None,
        }
    }
}

fn count_preceding_backslashes(s: &str, before_idx: usize) -> usize {
    s.as_bytes()[..before_idx]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
}

fn strip_unescaped_case_suffix(query: &str) -> (&str, Option<bool>) {
    if query.len() >= 2 {
        let split_at = query.len() - 2;
        let tail = &query[split_at..];
        if (tail == r"\c" || tail == r"\C")
            && count_preceding_backslashes(query, split_at).is_multiple_of(2)
        {
            return (&query[..split_at], Some(tail == r"\c"));
        }
    }
    (query, None)
}

#[derive(Debug, Clone)]
pub struct ParsedSearchQuery {
    pub query: String,
    pub is_hex: bool,
    pub regex: Option<regex::bytes::Regex>,
}

impl ParsedSearchQuery {
    pub fn parse(query: &str) -> crate::Result<Self> {
        Self::parse_with_mode(query, QueryMode::Auto)
    }

    pub fn parse_with_mode(query: &str, mode: QueryMode) -> crate::Result<Self> {
        Self::parse_with_options(query, SearchQueryOptions::from(mode))
    }

    pub fn parse_with_options(query: &str, opts: SearchQueryOptions) -> crate::Result<Self> {
        if opts.mode == QueryMode::Hex && (opts.literal || opts.case_insensitive.is_some()) {
            return Err(crate::Error::InvalidOperation(
                "hex search mode cannot be combined with literal or case_insensitive options"
                    .to_string(),
            ));
        }
        if query.is_empty() {
            return Ok(Self {
                query: query.to_string(),
                is_hex: opts.mode == QueryMode::Hex,
                regex: None,
            });
        }
        if opts.mode == QueryMode::Hex {
            return Self::parse_strict_hex(query);
        }

        if opts.literal {
            let escaped = regex::escape(query);
            let ci = opts.case_insensitive.unwrap_or(false);
            let mut builder = regex::bytes::RegexBuilder::new(&escaped);
            builder.case_insensitive(ci);
            let re = builder.build()?;
            return Ok(Self {
                query: query.to_string(),
                is_hex: false,
                regex: Some(re),
            });
        }

        let (clean_query, forced_case) = strip_unescaped_case_suffix(query);
        if clean_query.is_empty() {
            return Err(crate::Error::InvalidOperation(
                "search pattern cannot be empty after stripping \\c/\\C modifier".to_string(),
            ));
        }

        let case_insensitive = opts.case_insensitive.unwrap_or_else(|| {
            forced_case.unwrap_or_else(|| !clean_query.chars().any(|c| c.is_uppercase()))
        });
        let is_hex = opts.mode == QueryMode::Auto
            && forced_case.is_none()
            && opts.case_insensitive.is_none()
            && (is_space_separated_hex(clean_query) || contains_backslash_hex_escape(clean_query));
        let re = if is_hex {
            Self::build_auto_hex_regex(clean_query)?
        } else {
            let mut builder = regex::bytes::RegexBuilder::new(clean_query);
            builder.case_insensitive(case_insensitive);
            builder.build()?
        };
        Ok(Self {
            query: query.to_string(),
            is_hex,
            regex: Some(re),
        })
    }

    fn parse_strict_hex(query: &str) -> crate::Result<Self> {
        let normalized = normalize_hex_query(query)?;
        let mut bytes = Vec::new();
        for part in normalized.split_whitespace() {
            let b = u8::from_str_radix(part, crate::config::HEX_RADIX)
                .map_err(|_| crate::Error::InvalidOperation(format!("Invalid hex byte '{}'", part)))?;
            bytes.push(b);
        }
        Ok(Self {
            query: query.to_string(),
            is_hex: true,
            regex: Some(compile_byte_literal_regex(&bytes)?),
        })
    }

    fn build_auto_hex_regex(clean_query: &str) -> crate::Result<regex::bytes::Regex> {
        let decoded = if is_space_separated_hex(clean_query) {
            clean_query
                .split_whitespace()
                .filter_map(|p| u8::from_str_radix(p, crate::config::HEX_RADIX).ok())
                .collect()
        } else {
            decode_backslash_hex_escapes(clean_query)
        };
        compile_byte_literal_regex(&decoded)
    }
}

fn is_space_separated_hex(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    for part in trimmed.split_whitespace() {
        if part.len() != 2 || !part.chars().all(|c| c.is_ascii_hexdigit()) {
            return false;
        }
    }
    true
}

fn contains_backslash_hex_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'x' && i + crate::config::HEX_ESCAPE_LOOKAHEAD < bytes.len() {
            let h1 = bytes[i + 2] as char;
            let h2 = bytes[i + crate::config::HEX_ESCAPE_LOOKAHEAD] as char;
            if h1.is_ascii_hexdigit() && h2.is_ascii_hexdigit() {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn decode_backslash_hex_escapes(s: &str) -> Vec<u8> {
    let mut decoded = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'x' && i + crate::config::HEX_ESCAPE_LOOKAHEAD < bytes.len() {
            let h1 = bytes[i + 2] as char;
            let h2 = bytes[i + crate::config::HEX_ESCAPE_LOOKAHEAD] as char;
            if h1.is_ascii_hexdigit() && h2.is_ascii_hexdigit() {
                let hex_str = format!("{}{}", h1, h2);
                if let Ok(b) = u8::from_str_radix(&hex_str, crate::config::HEX_RADIX) {
                    decoded.push(b);
                    i += crate::config::HEX_ESCAPE_BYTE_LEN;
                    continue;
                }
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    decoded
}

pub use crate::config::GrepSearchState;

#[derive(Debug, Clone)]
pub struct GrepSearchResult {
    pub query: String,
    pub matches: Vec<GrepMatch>,
    pub active_match_index: Option<usize>,
    pub has_more_forward: bool,
    pub has_more_backward: bool,
}

struct GrepSink {
    matches: Vec<GrepMatch>,
}

pub struct GrepSearchEngine;

fn format_panic_err(err: Box<dyn std::any::Any + Send>) -> crate::Error {
    let msg = if let Some(s) = err.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "Unknown panic".to_string()
    };
    crate::Error::RegexError(format!("Panic: {}", msg))
}

fn execute_search(
    file_path: &Path,
    query_str: &str,
    cursor_offset: u64,
    match_limit: usize,
    cancel_token: &Arc<AtomicBool>,
    buffer_data: &Arc<Vec<u8>>,
    buffer_start_offset: u64,
    buffer_size: usize,
    search_chunk_size: usize,
) -> crate::Result<GrepSearchResult> {
    let parsed = ParsedSearchQuery::parse(query_str)?;
    let Some(re) = parsed.regex else {
        return Ok(GrepSearchResult {
            query: query_str.to_string(),
            matches: Vec::new(),
            active_match_index: None,
            has_more_forward: false,
            has_more_backward: false,
        });
    };

    let target_count = (match_limit / 2) + 1;
    let cursor_idx = cursor_offset.saturating_sub(buffer_start_offset) as usize;
    let cursor_idx = std::cmp::min(cursor_idx, buffer_size);

    let forward_sink = search_forward_chunks(
        file_path,
        &re,
        buffer_data,
        buffer_start_offset,
        buffer_size,
        cursor_idx,
        target_count,
        search_chunk_size,
        cancel_token,
    )?;

    let backward_sink = search_backward_chunks(
        file_path,
        &re,
        buffer_data,
        buffer_start_offset,
        buffer_size,
        cursor_idx,
        target_count,
        search_chunk_size,
        cancel_token,
    )?;

    GrepSearchEngine::assemble_search_result(
        query_str.to_string(),
        forward_sink.matches,
        backward_sink.matches,
        cursor_offset,
        match_limit,
        target_count,
    )
}

impl GrepSearchEngine {
    pub fn search_file(
        file_path: PathBuf,
        query_str: String,
        cursor_offset: u64,
        match_limit: usize,
        tx: std::sync::mpsc::Sender<crate::Result<GrepSearchResult>>,
        cancel_token: Arc<AtomicBool>,
        buffer_data: Arc<Vec<u8>>,
        buffer_start_offset: u64,
        buffer_size: usize,
        search_chunk_size: usize,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute_search(
                    &file_path,
                    &query_str,
                    cursor_offset,
                    match_limit,
                    &cancel_token,
                    &buffer_data,
                    buffer_start_offset,
                    buffer_size,
                    search_chunk_size,
                )
            }));

            let final_res = res.unwrap_or_else(|err| Err(format_panic_err(err)));
            let _ = tx.send(final_res);
        })
    }

    /// Streams bidirectional SIMD search directly over a [`crate::backing::BackingReadHandle`]
    /// on a background worker thread with panic isolation and zero byte copies.
    pub fn search_backing_async(
        file_path: PathBuf,
        query_str: String,
        cursor_offset: u64,
        match_limit: usize,
        tx: std::sync::mpsc::Sender<crate::Result<GrepSearchResult>>,
        cancel_token: Arc<AtomicBool>,
        handle: crate::backing::BackingReadHandle,
        search_chunk_size: usize,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let target_count = (match_limit / 2) + 1;
                let (fwd, bwd) = crate::search_stream::stream_search_bidirectional(
                    &handle,
                    &file_path,
                    &query_str,
                    cursor_offset,
                    target_count,
                    search_chunk_size,
                    &cancel_token,
                )?;
                let mut assembled = Self::assemble_search_result(
                    query_str,
                    fwd.matches,
                    bwd.matches,
                    cursor_offset,
                    match_limit,
                    target_count,
                )?;
                if !fwd.done {
                    assembled.has_more_forward = true;
                }
                if !bwd.done {
                    assembled.has_more_backward = true;
                }
                Ok(assembled)
            }));
            let final_res = res.unwrap_or_else(|err| Err(format_panic_err(err)));
            let _ = tx.send(final_res);
        })
    }

    fn assemble_search_result(
        query_str: String,
        mut forward_matches: Vec<GrepMatch>,
        mut backward_matches: Vec<GrepMatch>,
        cursor_offset: u64,
        match_limit: usize,
        target_count: usize,
    ) -> crate::Result<GrepSearchResult> {
        if backward_matches.len() > target_count {
            let keep_start = backward_matches.len() - target_count;
            backward_matches = backward_matches.split_off(keep_start);
        }

        let fwd_cap = match_limit.div_ceil(2);
        let bwd_cap = match_limit / 2;

        let mut has_more_backward = false;
        if backward_matches.len() > bwd_cap {
            has_more_backward = true;
            let drain_len = backward_matches.len() - bwd_cap;
            backward_matches.drain(0..drain_len);
        }

        let mut has_more_forward = false;
        if forward_matches.len() > fwd_cap {
            has_more_forward = true;
            forward_matches.truncate(fwd_cap);
        }

        let mut combined = Vec::new();
        combined.extend(backward_matches);
        combined.extend(forward_forward_matches(forward_matches));
        combined.sort_by_key(|m| m.start);

        let active_match_index = find_closest_match_idx(&combined, cursor_offset);

        Ok(GrepSearchResult {
            query: query_str,
            matches: combined,
            active_match_index,
            has_more_forward,
            has_more_backward,
        })
    }
}

fn forward_forward_matches(forward_matches: Vec<GrepMatch>) -> Vec<GrepMatch> {
    forward_matches
}

fn find_closest_match_idx(combined: &[GrepMatch], cursor_offset: u64) -> Option<usize> {
    if combined.is_empty() {
        return None;
    }
    let mut active_idx = None;
    let mut min_diff = u64::MAX;
    for (idx, m) in combined.iter().enumerate() {
        let diff = m.start.abs_diff(cursor_offset);
        if diff < min_diff {
            min_diff = diff;
            active_idx = Some(idx);
        }
    }
    active_idx
}

fn search_forward_chunks(
    file_path: &Path,
    re: &regex::bytes::Regex,
    buffer_data: &Arc<Vec<u8>>,
    buffer_start_offset: u64,
    buffer_size: usize,
    cursor_idx: usize,
    target_count: usize,
    search_chunk_size: usize,
    cancel_token: &Arc<AtomicBool>,
) -> crate::Result<GrepSink> {
    let start_idx = cursor_idx.min(buffer_data.len());
    let end_idx = buffer_size.min(buffer_data.len()).max(start_idx);
    let forward_slice = &buffer_data[start_idx..end_idx];
    let step = search_chunk_size.max(1);
    let mut matches = Vec::new();

    let mut chunk_offset = 0;
    while chunk_offset < forward_slice.len() {
        if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::Error::RegexError("Cancelled".to_string()));
        }
        let chunk_end = std::cmp::min(chunk_offset + step, forward_slice.len());
        let slice_chunk = &forward_slice[chunk_offset..chunk_end];
        let base_abs = buffer_start_offset + start_idx as u64 + chunk_offset as u64;

        for m in re.find_iter(slice_chunk) {
            if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::Error::RegexError("Cancelled".to_string()));
            }
            let start_abs = base_abs + m.start() as u64;
            let end_abs = base_abs + m.end() as u64;
            let start_buf = start_abs.saturating_sub(buffer_start_offset);
            let end_buf = end_abs.saturating_sub(buffer_start_offset);
            let preview = extract_preview(&buffer_data[0..end_idx], start_buf, end_buf);
            matches.push(GrepMatch {
                file_path: file_path.to_path_buf(),
                start: start_abs,
                end: end_abs,
                preview,
            });
            if matches.len() >= target_count {
                return Ok(GrepSink { matches });
            }
        }
        chunk_offset += step;
    }
    Ok(GrepSink { matches })
}

fn search_backward_chunks(
    file_path: &Path,
    re: &regex::bytes::Regex,
    buffer_data: &Arc<Vec<u8>>,
    buffer_start_offset: u64,
    buffer_size: usize,
    cursor_idx: usize,
    target_count: usize,
    search_chunk_size: usize,
    cancel_token: &Arc<AtomicBool>,
) -> crate::Result<GrepSink> {
    let clamped_cursor = cursor_idx.min(buffer_data.len());
    let valid_end = buffer_size.min(buffer_data.len());
    let backward_slice = &buffer_data[0..clamped_cursor];
    let step = search_chunk_size.max(1);
    let mut matches = Vec::new();

    let mut chunk_end = clamped_cursor;
    while chunk_end > 0 {
        if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(crate::Error::RegexError("Cancelled".to_string()));
        }
        let chunk_start = chunk_end.saturating_sub(step);
        let slice_chunk = &backward_slice[chunk_start..chunk_end];
        let base_abs = buffer_start_offset + chunk_start as u64;

        let mut chunk_matches: Vec<GrepMatch> = Vec::new();
        for m in re.find_iter(slice_chunk) {
            if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::Error::RegexError("Cancelled".to_string()));
            }
            let start_abs = base_abs + m.start() as u64;
            let end_abs = base_abs + m.end() as u64;
            let start_buf = start_abs.saturating_sub(buffer_start_offset);
            let end_buf = end_abs.saturating_sub(buffer_start_offset);
            let preview = extract_preview(&buffer_data[0..valid_end], start_buf, end_buf);
            chunk_matches.push(GrepMatch {
                file_path: file_path.to_path_buf(),
                start: start_abs,
                end: end_abs,
                preview,
            });
        }
        matches.splice(0..0, chunk_matches);
        if matches.len() >= target_count {
            break;
        }
        chunk_end = chunk_start;
    }
    Ok(GrepSink { matches })
}

pub(crate) fn extract_preview(bytes: &[u8], start: u64, end: u64) -> String {
    let start_idx = (start as usize).min(bytes.len());
    let max_end = start_idx.saturating_add(crate::config::MAX_SEARCH_PREVIEW_MATCH_BYTES);
    let end_idx = (end as usize).min(bytes.len()).min(max_end).max(start_idx);

    let mut line_start = start_idx;
    let limit_back = start_idx.saturating_sub(crate::config::SEARCH_PREVIEW_PADDING);
    while line_start > limit_back {
        if line_start == 0 {
            break;
        }
        if bytes[line_start - 1] == b'\n' || bytes[line_start - 1] == b'\r' {
            break;
        }
        line_start -= 1;
    }

    let mut line_end = end_idx;
    let limit_forward = std::cmp::min(bytes.len(), end_idx.saturating_add(crate::config::SEARCH_PREVIEW_PADDING));
    while line_end < limit_forward {
        if bytes[line_end] == b'\n' || bytes[line_end] == b'\r' {
            break;
        }
        line_end += 1;
    }

    let slice = &bytes[line_start..line_end];
    let s = String::from_utf8_lossy(slice);
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        out.push(if c.is_ascii_control() { ' ' } else { c });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex_syntax::ast::visit;

    #[test]
    fn test_grep_search_result_fields() {
        let result = GrepSearchResult {
            query: "test".to_string(),
            matches: vec![],
            active_match_index: Some(0),
            has_more_forward: true,
            has_more_backward: false,
        };
        assert_eq!(result.query, "test");
        assert!(result.matches.is_empty());
        assert_eq!(result.active_match_index, Some(0));
        assert!(result.has_more_forward);
        assert!(!result.has_more_backward);
    }

    #[test]
    fn test_query_flags_tracker() {
        // Create an AST with case-insensitive flag (?i)
        let ast = regex_syntax::ast::parse::Parser::new()
            .parse("(?i)abc")
            .unwrap();
        let tracker = QueryFlagsTracker::default();
        let tracker = visit(&ast, tracker).unwrap();
        assert!(tracker.has_case_insensitive);
        assert!(!tracker.has_multiline);

        // Create an AST with multiline (?m)
        let ast = regex_syntax::ast::parse::Parser::new()
            .parse("(?m)abc")
            .unwrap();
        let tracker = QueryFlagsTracker::default();
        let tracker = visit(&ast, tracker).unwrap();
        assert!(!tracker.has_case_insensitive);
        assert!(tracker.has_multiline);
    }

    #[test]
    fn test_smart_case_fallback() {
        // No uppercase -> case-insensitive
        let q1 = ParsedSearchQuery::parse("hello").unwrap();
        assert!(!q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"HELLO"));

        // Has uppercase -> case-sensitive
        let q2 = ParsedSearchQuery::parse("Hello").unwrap();
        assert!(!q2.is_hex);
        assert!(!q2.regex.as_ref().unwrap().is_match(b"hello"));
        assert!(q2.regex.as_ref().unwrap().is_match(b"Hello"));
    }

    #[test]
    fn test_vim_style_modifier_suffixes() {
        // Ends with \c -> case-insensitive
        let q1 = ParsedSearchQuery::parse("Hello\\c").unwrap();
        assert!(!q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"hello"));

        // Ends with \C -> case-sensitive
        let q2 = ParsedSearchQuery::parse("hello\\C").unwrap();
        assert!(!q2.is_hex);
        assert!(!q2.regex.as_ref().unwrap().is_match(b"HELLO"));
    }

    #[test]
    fn test_hex_decoding_patterns() {
        // Space-separated hex
        let q1 = ParsedSearchQuery::parse("49 6d 70").unwrap();
        assert!(q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"Impl"));

        // Backslash escapes
        let q2 = ParsedSearchQuery::parse("\\xff\\xd8").unwrap();
        assert!(q2.is_hex);
        assert!(q2.regex.as_ref().unwrap().is_match(&[0xff, 0xd8]));
    }

    #[test]
    fn test_bidirectional_search() {
        let temp_dir = std::env::temp_dir();
        let file_path = temp_dir.join("hexing_test_grep.txt");
        let content = b"line 1\nmatch here\nline 3\nmatch here again\nline 5\n";
        std::fs::write(&file_path, content).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));
        let buffer_data = Arc::new(content.to_vec());
        let buffer_size = content.len();

        // Start search at cursor_offset = 12 (right at "match here\n")
        let handle = GrepSearchEngine::search_file(
            file_path.clone(),
            "match".to_string(),
            12,
            10,
            tx,
            cancel_token,
            buffer_data,
            0,
            buffer_size,
            100 * 1024 * 1024,
        );

        handle.join().unwrap();
        let result = rx.recv().unwrap().unwrap();

        assert_eq!(result.matches.len(), 2);
        assert_eq!(result.active_match_index, Some(0)); // closest to 12
        assert!(!result.has_more_forward);
        assert!(!result.has_more_backward);

        let _ = std::fs::remove_file(file_path);
    }

    #[test]
    fn test_panic_catching_search() {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));
        // Intentionally mismatched buffer size vs data length to trigger a panic inside run_search slicing
        let buffer_data = Arc::new(vec![0, 1, 2]);
        let buffer_size = 10;

        let handle = GrepSearchEngine::search_file(
            PathBuf::from("dummy.txt"),
            "test".to_string(),
            8,
            10,
            tx,
            cancel_token,
            buffer_data,
            0,
            buffer_size,
            100 * 1024 * 1024,
        );

        handle.join().unwrap();
        let result = rx.recv().unwrap();

        // Mismatched buffer_size > buffer_data.len() is now safely clamped without panicking.
        match result {
            Ok(res) => {
                assert!(res.matches.is_empty());
            }
            other => panic!("Expected safe clamped Ok(empty), got: {:?}", other),
        }
    }
}

#[inline(always)]
pub fn debug_log(_msg: &str) {}
use crate::config::fuzzy_score_consts;

/// Calculates a fuzzy match score for an in-memory candidate target string against a query.
/// Returns `Some(score)` if all characters in `query` match sequentially in `target`,
/// or `None` if the target does not contain the query sequence.
pub fn fuzzy_match_score(query: &str, target: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }

    let query_chars: Vec<char> = query.chars().map(|c| c.to_ascii_lowercase()).collect();
    let target_chars: Vec<char> = target.chars().collect();

    let mut score = fuzzy_score_consts::BASE;
    let mut q_idx = 0;
    let mut last_match_idx: Option<usize> = None;

    for (t_idx, &t_char) in target_chars.iter().enumerate() {
        let t_lower = t_char.to_ascii_lowercase();
        if t_lower == query_chars[q_idx] {
            let is_boundary = t_idx == 0 || {
                let prev = target_chars[t_idx - 1];
                prev == ' ' || prev == '_' || prev == '-' || prev == '/' || prev == '.' || prev == ':'
            };
            if is_boundary {
                score = score.saturating_add(fuzzy_score_consts::BOUNDARY_BONUS);
            }

            if let Some(prev_idx) = last_match_idx {
                if t_idx == prev_idx + 1 {
                    score = score.saturating_add(fuzzy_score_consts::CONSECUTIVE_BONUS);
                }
            } else {
                let early_bonus = fuzzy_score_consts::EARLY_MATCH_MAX_BONUS.saturating_sub(t_idx as u32);
                score = score.saturating_add(early_bonus);
            }

            last_match_idx = Some(t_idx);
            q_idx += 1;
            if q_idx == query_chars.len() {
                let len_diff = (target_chars.len().saturating_sub(query_chars.len())) as u32;
                score = score.saturating_sub(len_diff);
                return Some(score);
            }
        }
    }

    None
}
