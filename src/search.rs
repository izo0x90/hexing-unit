use regex_syntax::ast::{Ast, Error as AstError, Flag, FlagsItemKind, GroupKind, Visitor, visit};
use std::path::PathBuf;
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

#[derive(Debug, Clone)]
pub struct ParsedSearchQuery {
    pub query: String,
    pub is_hex: bool,
    pub regex: Option<regex::bytes::Regex>,
}

impl ParsedSearchQuery {
    pub fn parse(query: &str) -> crate::Result<Self> {
        if query.is_empty() {
            return Ok(Self {
                query: query.to_string(),
                is_hex: false,
                regex: None,
            });
        }

        let mut forced_case_insensitivity = None;
        let mut clean_query = query.to_string();

        if clean_query.ends_with("\\c") {
            forced_case_insensitivity = Some(true);
            clean_query.truncate(clean_query.len() - 2);
        } else if clean_query.ends_with("\\C") {
            forced_case_insensitivity = Some(false);
            clean_query.truncate(clean_query.len() - 2);
        }

        let is_case_insensitive = forced_case_insensitivity
            .unwrap_or_else(|| !clean_query.chars().any(|c| c.is_uppercase()));

        let is_hex =
            is_space_separated_hex(&clean_query) || contains_backslash_hex_escape(&clean_query);

        let regex = if is_hex {
            let decoded = if is_space_separated_hex(&clean_query) {
                let mut bytes = Vec::new();
                for part in clean_query.split_whitespace() {
                    if let Ok(b) = u8::from_str_radix(part, 16) {
                        bytes.push(b);
                    }
                }
                bytes
            } else {
                decode_backslash_hex_escapes(&clean_query)
            };

            let mut regex_pattern = String::from("(?-u)");
            for &byte in &decoded {
                regex_pattern.push_str(&format!("\\x{:02x}", byte));
            }
            let re = regex::bytes::Regex::new(&regex_pattern)?;
            Some(re)
        } else {
            let ast = regex_syntax::ast::parse::Parser::new().parse(&clean_query)?;
            let tracker = QueryFlagsTracker::default();
            let _tracker = visit(&ast, tracker).unwrap_or_default();

            let mut builder = regex::bytes::RegexBuilder::new(&clean_query);
            builder.case_insensitive(is_case_insensitive);
            let re = builder.build()?;
            Some(re)
        };

        Ok(Self {
            query: query.to_string(),
            is_hex,
            regex,
        })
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
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'x' {
            if i + 3 < bytes.len() {
                let h1 = bytes[i + 2] as char;
                let h2 = bytes[i + 3] as char;
                if h1.is_ascii_hexdigit() && h2.is_ascii_hexdigit() {
                    return true;
                }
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
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'x' {
            if i + 3 < bytes.len() {
                let h1 = bytes[i + 2] as char;
                let h2 = bytes[i + 3] as char;
                if h1.is_ascii_hexdigit() && h2.is_ascii_hexdigit() {
                    let hex_str = format!("{}{}", h1, h2);
                    if let Ok(b) = u8::from_str_radix(&hex_str, 16) {
                        decoded.push(b);
                        i += 4;
                        continue;
                    }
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

pub struct GrepSearchEngine;

impl GrepSearchEngine {
    pub fn search_file(
        file_path: PathBuf,
        query_str: String,
        cursor_offset: u64,
        match_limit: usize,
        tx: std::sync::mpsc::Sender<crate::Result<GrepSearchResult>>,
        cancel_token: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let run_search = move || -> crate::Result<GrepSearchResult> {
                let parsed = ParsedSearchQuery::parse(&query_str)?;
                let re = match parsed.regex {
                    Some(re) => re,
                    None => {
                        return Ok(GrepSearchResult {
                            query: query_str.clone(),
                            matches: Vec::new(),
                            active_match_index: None,
                            has_more_forward: false,
                            has_more_backward: false,
                        });
                    }
                };

                let bytes = std::fs::read(&file_path)?;
                let target_count = (match_limit / 2) + 1;

                // Forward scan
                let mut forward_matches = Vec::new();
                let scan_start = std::cmp::min(cursor_offset as usize, bytes.len());
                for m in re.find_iter(&bytes[scan_start..]) {
                    if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(crate::Error::RegexError("Cancelled".to_string()));
                    }

                    let start_abs = scan_start as u64 + m.start() as u64;
                    let end_abs = scan_start as u64 + m.end() as u64;
                    let preview = extract_preview(&bytes, start_abs, end_abs);

                    forward_matches.push(GrepMatch {
                        file_path: file_path.clone(),
                        start: start_abs,
                        end: end_abs,
                        preview,
                    });

                    if forward_matches.len() == target_count {
                        break;
                    }
                }

                // Backward scan
                let mut backward_matches = Vec::new();
                let mut current_end = scan_start;
                let chunk_size = 128 * crate::buffered_file::size::KB as usize; // 128KB chunks

                while current_end > 0 && backward_matches.len() < target_count {
                    if cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(crate::Error::RegexError("Cancelled".to_string()));
                    }

                    let current_start = current_end.saturating_sub(chunk_size);
                    let mut chunk_matches = Vec::new();

                    for m in re.find_iter(&bytes[current_start..current_end]) {
                        let start_abs = (current_start + m.start()) as u64;
                        let end_abs = (current_start + m.end()) as u64;
                        let preview = extract_preview(&bytes, start_abs, end_abs);

                        chunk_matches.push(GrepMatch {
                            file_path: file_path.clone(),
                            start: start_abs,
                            end: end_abs,
                            preview,
                        });
                    }

                    let prev_len = backward_matches.len();
                    let needed = target_count - prev_len;

                    if chunk_matches.len() >= needed {
                        let keep_start = chunk_matches.len() - needed;
                        let mut to_add = chunk_matches.split_off(keep_start);
                        to_add.append(&mut backward_matches);
                        backward_matches = to_add;
                        break;
                    } else {
                        chunk_matches.append(&mut backward_matches);
                        backward_matches = chunk_matches;
                    }

                    current_end = current_start;
                }

                // Apply Limit+1 indicators
                let mut has_more_backward = false;
                if backward_matches.len() > match_limit / 2 {
                    has_more_backward = true;
                    let drain_len = backward_matches.len() - (match_limit / 2);
                    backward_matches.drain(0..drain_len);
                }

                let mut has_more_forward = false;
                if forward_matches.len() > match_limit / 2 {
                    has_more_forward = true;
                    forward_matches.truncate(match_limit / 2);
                }

                // Combine and sort
                let mut combined = Vec::new();
                combined.extend(backward_matches);
                combined.extend(forward_matches);
                combined.sort_by_key(|m| m.start);

                // Find active match (closest to initial cursor offset)
                let mut active_match_index = None;
                let mut min_diff = u64::MAX;
                for (idx, m) in combined.iter().enumerate() {
                    let diff = m.start.abs_diff(cursor_offset);
                    if diff < min_diff {
                        min_diff = diff;
                        active_match_index = Some(idx);
                    }
                }

                Ok(GrepSearchResult {
                    query: query_str.clone(),
                    matches: combined,
                    active_match_index,
                    has_more_forward,
                    has_more_backward,
                })
            };

            let res = run_search();
            let _ = tx.send(res);
        })
    }
}

fn extract_preview(bytes: &[u8], start: u64, end: u64) -> String {
    let start_idx = start as usize;
    let end_idx = end as usize;

    let mut line_start = start_idx;
    let limit_back = start_idx.saturating_sub(60);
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
    let limit_forward = std::cmp::min(bytes.len(), end_idx + 60);
    while line_end < limit_forward {
        if bytes[line_end] == b'\n' || bytes[line_end] == b'\r' {
            break;
        }
        line_end += 1;
    }

    let slice = &bytes[line_start..line_end];
    let s = String::from_utf8_lossy(slice);

    s.chars()
        .map(|c| if c.is_ascii_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        std::fs::write(
            &file_path,
            b"line 1\nmatch here\nline 3\nmatch here again\nline 5\n",
        )
        .unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));

        // Start search at cursor_offset = 12 (right at "match here\n")
        let handle = GrepSearchEngine::search_file(
            file_path.clone(),
            "match".to_string(),
            12,
            10,
            tx,
            cancel_token,
        );

        handle.join().unwrap();
        let result = rx.recv().unwrap().unwrap();

        assert_eq!(result.matches.len(), 2);
        assert_eq!(result.active_match_index, Some(0)); // closest to 12
        assert!(!result.has_more_forward);
        assert!(!result.has_more_backward);

        let _ = std::fs::remove_file(file_path);
    }
}
