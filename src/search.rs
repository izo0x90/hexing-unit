use regex_syntax::ast::{Ast, Error as AstError, Flag, FlagsItemKind, GroupKind, Visitor};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::backing::BackingReadHandle;
use crate::hex_pattern::{
    is_auto_backslash_masked_hex, is_auto_masked_hex, CompiledSearchMatcher, MaskedHexPattern,
};
use crate::search_stream::SearchStopReason;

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
    /// TUI auto-detection: space-separated hex pairs, masked hex, or `\xNN` trigger hex mode.
    #[default]
    Auto,
    /// Strictly text/regex mode (never hijacked into hex byte mode).
    Text,
    /// Strictly raw/masked hex byte sequence (`"DE AD"`, `"48 8B ?? 4? C3"`, `"0xDE 0xAD"`).
    Hex,
}

/// Validates and normalizes a strict (optionally wildcarded) hex query into
/// space-separated lowercase byte/nibble pairs (e.g. `"48 8b ?? 4? c3"`).
/// Rejects bare `"0x"`/`"\x"`, non-hex characters, all-wildcard queries, and odd-nibble tokens.
pub fn normalize_hex_query(raw: &str) -> crate::Result<String> {
    let pat = MaskedHexPattern::parse_strict(raw)?;
    Ok(pat.normalized().to_string())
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
    for (suffix, case_insensitive) in [(r"\c", true), (r"\C", false)] {
        if let Some(prefix) = query.strip_suffix(suffix) {
            if count_preceding_backslashes(query, prefix.len()).is_multiple_of(2) {
                return (prefix, Some(case_insensitive));
            }
        }
    }
    (query, None)
}

#[derive(Debug, Clone)]
pub struct ParsedSearchQuery {
    pub query: String,
    pub is_hex: bool,
    pub normalized_hex: Option<String>,
    pub regex: Option<regex::bytes::Regex>,
    pub matcher: Option<CompiledSearchMatcher>,
}

impl ParsedSearchQuery {
    pub fn parse(query: &str) -> crate::Result<Self> {
        Self::parse_with_mode(query, QueryMode::Auto)
    }

    pub fn parse_with_mode(query: &str, mode: QueryMode) -> crate::Result<Self> {
        Self::parse_with_options(query, SearchQueryOptions::from(mode))
    }

    /// Returns true if the query compiled to no matcher (empty query).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.matcher.is_none()
    }

    /// Returns true if the compiled matcher finds a match anywhere in `bytes`.
    pub fn is_match(&self, bytes: &[u8]) -> bool {
        self.matcher
            .as_ref()
            .is_some_and(|m| m.is_match(bytes))
    }

    pub fn parse_with_options(query: &str, opts: SearchQueryOptions) -> crate::Result<Self> {
        if opts.mode == QueryMode::Hex && (opts.literal || opts.case_insensitive == Some(true)) {
            return Err(crate::Error::InvalidOperation(
                "hex search mode cannot be combined with literal or case_insensitive options"
                    .to_string(),
            ));
        }
        if query.is_empty() {
            return Ok(Self {
                query: query.to_string(),
                is_hex: opts.mode == QueryMode::Hex,
                normalized_hex: None,
                regex: None,
                matcher: None,
            });
        }
        if opts.mode == QueryMode::Hex {
            return Self::from_masked_hex(query, MaskedHexPattern::parse_strict(query)?);
        }
        if opts.literal {
            let escaped = regex::escape(query);
            let ci = opts.case_insensitive.unwrap_or(false);
            let mut builder = regex::bytes::RegexBuilder::new(&escaped);
            builder.case_insensitive(ci);
            return Self::from_regex(query, builder.build()?);
        }

        let (clean_query, forced_case) = strip_unescaped_case_suffix(query);
        if clean_query.is_empty() {
            return Err(crate::Error::InvalidOperation(
                "search pattern cannot be empty after stripping \\c/\\C modifier".to_string(),
            ));
        }

        let allow_auto_hex = opts.mode == QueryMode::Auto
            && forced_case.is_none()
            && opts.case_insensitive.is_none();
        if allow_auto_hex {
            if let Some(pat) = Self::try_parse_auto_hex(clean_query)? {
                return Self::from_masked_hex(query, pat);
            }
        }

        let case_insensitive = opts.case_insensitive.unwrap_or_else(|| {
            forced_case.unwrap_or_else(|| !clean_query.chars().any(|c| c.is_uppercase()))
        });
        let mut builder = regex::bytes::RegexBuilder::new(clean_query);
        builder.case_insensitive(case_insensitive);
        Self::from_regex(query, builder.build()?)
    }

    fn from_regex(query: &str, re: regex::bytes::Regex) -> crate::Result<Self> {
        Ok(Self {
            query: query.to_string(),
            is_hex: false,
            normalized_hex: None,
            regex: Some(re.clone()),
            matcher: Some(CompiledSearchMatcher::Regex(re)),
        })
    }

    fn from_masked_hex(query: &str, pat: MaskedHexPattern) -> crate::Result<Self> {
        let normalized_hex = Some(pat.normalized().to_string());
        let exact_re = pat.exact_regex();
        Ok(Self {
            query: query.to_string(),
            is_hex: true,
            normalized_hex,
            regex: exact_re,
            matcher: Some(CompiledSearchMatcher::MaskedHex(pat)),
        })
    }

    fn try_parse_auto_hex(clean_query: &str) -> crate::Result<Option<MaskedHexPattern>> {
        if is_auto_backslash_masked_hex(clean_query) {
            return MaskedHexPattern::parse_backslash_wildcard_sequence(clean_query).map(Some);
        }
        if is_auto_masked_hex(clean_query) {
            return MaskedHexPattern::parse_strict(clean_query).map(Some);
        }
        if is_space_separated_hex(clean_query) {
            return MaskedHexPattern::parse_strict(clean_query).map(Some);
        }
        if contains_backslash_hex_escape(clean_query) {
            let decoded = decode_backslash_hex_escapes(clean_query);
            return MaskedHexPattern::from_exact_bytes(&decoded).map(Some);
        }
        Ok(None)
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
        if bytes[i] == b'\\'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'x'
            && i + crate::config::HEX_ESCAPE_LOOKAHEAD < bytes.len()
        {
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
        if bytes[i] == b'\\'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'x'
            && i + crate::config::HEX_ESCAPE_LOOKAHEAD < bytes.len()
        {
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
    pub is_hex: bool,
    pub start_offset: u64,
    pub bytes_scanned: u64,
    pub stop_reason: SearchStopReason,
    pub done: bool,
    pub matches: Vec<GrepMatch>,
    pub active_match_index: Option<usize>,
    pub has_more_forward: bool,
    pub has_more_backward: bool,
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

fn shift_matches(matches: &mut [GrepMatch], base_offset: u64) {
    if base_offset == 0 {
        return;
    }
    for m in matches {
        m.start = m.start.saturating_add(base_offset);
        m.end = m.end.saturating_add(base_offset);
    }
}

fn empty_grep_result(query_str: String, is_hex: bool, cursor_offset: u64) -> GrepSearchResult {
    GrepSearchResult {
        query: query_str,
        is_hex,
        start_offset: cursor_offset,
        bytes_scanned: 0,
        stop_reason: SearchStopReason::Eof,
        done: true,
        matches: Vec::new(),
        active_match_index: None,
        has_more_forward: false,
        has_more_backward: false,
    }
}

fn finalize_bidirectional_result(
    query_str: String,
    is_hex: bool,
    cursor_offset: u64,
    fwd: crate::search_stream::StreamSearchResult,
    bwd: crate::search_stream::StreamSearchResult,
    match_limit: usize,
    target_count: usize,
) -> crate::Result<GrepSearchResult> {
    let bytes_scanned = fwd.bytes_scanned.saturating_add(bwd.bytes_scanned);
    let mut assembled = GrepSearchEngine::assemble_search_result(
        query_str,
        is_hex,
        cursor_offset,
        bytes_scanned,
        fwd.matches,
        bwd.matches,
        match_limit,
        target_count,
    )?;
    if !fwd.done {
        assembled.has_more_forward = true;
    }
    if !bwd.done {
        assembled.has_more_backward = true;
    }
    assembled.done = !assembled.has_more_forward && !assembled.has_more_backward;
    assembled.stop_reason = if assembled.done {
        SearchStopReason::Eof
    } else {
        SearchStopReason::MatchLimit
    };
    Ok(assembled)
}

#[allow(clippy::too_many_arguments)]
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
    let Some(matcher) = parsed.matcher.as_ref() else {
        return Ok(empty_grep_result(
            query_str.to_string(),
            parsed.is_hex,
            cursor_offset,
        ));
    };
    let valid_end = buffer_size.min(buffer_data.len());
    let shared = if valid_end == buffer_data.len() {
        Arc::clone(buffer_data)
    } else {
        Arc::new(buffer_data[..valid_end].to_vec())
    };
    let handle = BackingReadHandle::from_shared_bytes(shared);
    let target_count = (match_limit / 2) + 1;
    let rel_cursor = cursor_offset
        .saturating_sub(buffer_start_offset)
        .min(valid_end as u64);

    let (mut fwd, mut bwd) = crate::search_stream::stream_search_bidirectional_compiled(
        &handle,
        file_path,
        matcher,
        rel_cursor,
        target_count,
        search_chunk_size,
        cancel_token,
    )?;
    shift_matches(&mut fwd.matches, buffer_start_offset);
    shift_matches(&mut bwd.matches, buffer_start_offset);
    finalize_bidirectional_result(
        query_str.to_string(),
        parsed.is_hex,
        cursor_offset,
        fwd,
        bwd,
        match_limit,
        target_count,
    )
}

impl GrepSearchEngine {
    #[allow(clippy::too_many_arguments)]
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
    #[allow(clippy::too_many_arguments)]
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
                let parsed = ParsedSearchQuery::parse(&query_str)?;
                let Some(matcher) = parsed.matcher.as_ref() else {
                    return Ok(empty_grep_result(query_str, parsed.is_hex, cursor_offset));
                };
                let target_count = (match_limit / 2) + 1;
                let (fwd, bwd) = crate::search_stream::stream_search_bidirectional_compiled(
                    &handle,
                    &file_path,
                    matcher,
                    cursor_offset,
                    target_count,
                    search_chunk_size,
                    &cancel_token,
                )?;
                finalize_bidirectional_result(
                    query_str,
                    parsed.is_hex,
                    cursor_offset,
                    fwd,
                    bwd,
                    match_limit,
                    target_count,
                )
            }));
            let final_res = res.unwrap_or_else(|err| Err(format_panic_err(err)));
            let _ = tx.send(final_res);
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble_search_result(
        query_str: String,
        is_hex: bool,
        cursor_offset: u64,
        bytes_scanned: u64,
        mut forward_matches: Vec<GrepMatch>,
        mut backward_matches: Vec<GrepMatch>,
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
        combined.extend(forward_matches);
        combined.sort_by_key(|m| m.start);

        let active_match_index = find_closest_match_idx(&combined, cursor_offset);
        let done = !has_more_forward && !has_more_backward;

        Ok(GrepSearchResult {
            query: query_str,
            is_hex,
            start_offset: cursor_offset,
            bytes_scanned,
            stop_reason: if done {
                SearchStopReason::Eof
            } else {
                SearchStopReason::MatchLimit
            },
            done,
            matches: combined,
            active_match_index,
            has_more_forward,
            has_more_backward,
        })
    }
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
    let limit_forward = std::cmp::min(
        bytes.len(),
        end_idx.saturating_add(crate::config::SEARCH_PREVIEW_PADDING),
    );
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
            is_hex: false,
            start_offset: 0,
            bytes_scanned: 0,
            stop_reason: SearchStopReason::MatchLimit,
            done: false,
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
        let ast = regex_syntax::ast::parse::Parser::new()
            .parse("(?i)abc")
            .unwrap();
        let tracker = QueryFlagsTracker::default();
        let tracker = visit(&ast, tracker).unwrap();
        assert!(tracker.has_case_insensitive);
        assert!(!tracker.has_multiline);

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
        let q1 = ParsedSearchQuery::parse("hello").unwrap();
        assert!(!q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"HELLO"));

        let q2 = ParsedSearchQuery::parse("Hello").unwrap();
        assert!(!q2.is_hex);
        assert!(!q2.regex.as_ref().unwrap().is_match(b"hello"));
        assert!(q2.regex.as_ref().unwrap().is_match(b"Hello"));
    }

    #[test]
    fn test_vim_style_modifier_suffixes() {
        let q1 = ParsedSearchQuery::parse("Hello\\c").unwrap();
        assert!(!q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"hello"));

        let q2 = ParsedSearchQuery::parse("hello\\C").unwrap();
        assert!(!q2.is_hex);
        assert!(!q2.regex.as_ref().unwrap().is_match(b"HELLO"));
    }

    #[test]
    fn test_hex_decoding_patterns() {
        let q1 = ParsedSearchQuery::parse("49 6d 70").unwrap();
        assert!(q1.is_hex);
        assert!(q1.regex.as_ref().unwrap().is_match(b"Impl"));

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
        assert_eq!(result.active_match_index, Some(0));
        assert!(!result.has_more_forward);
        assert!(!result.has_more_backward);

        let _ = std::fs::remove_file(file_path);
    }

    #[test]
    fn test_panic_catching_search() {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));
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
                let early_bonus =
                    fuzzy_score_consts::EARLY_MATCH_MAX_BONUS.saturating_sub(t_idx as u32);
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
