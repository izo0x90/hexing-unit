//! Masked hexadecimal byte-pattern parser, validator, and SIMD/SWAR streaming matcher.
//!
//! Supports IDA/YARA/ImHex-style byte & nibble wildcards (`48 8B ?? 4? ?5 C3`,
//! standalone `?` in strict hex mode, `0x`/`\x` token prefixes, and concatenated pairs)
//! while maintaining zero-panic bounds, cancellation/deadline responsiveness, and
//! binary-aware anchor selection (preferring non-`0x00`/`0xFF` exact runs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use regex::bytes::Regex;

use crate::config::{HEX_RADIX, SEARCH_CANCEL_CHECK_MASK};
use crate::{Error, Result};

/// Maximum pattern length in bytes (strictly `< DEFAULT_SEARCH_OVERLAP_BYTES`).
pub const MAX_HEX_PATTERN_BYTES: usize = 2048;
/// Full-byte exact mask (`0xFF`).
pub const HEX_EXACT_MASK: u8 = 0xFF;
/// High-nibble mask (`0xF0`).
pub const HEX_HIGH_NIBBLE_MASK: u8 = 0xF0;
/// Low-nibble mask (`0x0F`).
pub const HEX_LOW_NIBBLE_MASK: u8 = 0x0F;

const HEX_NIBBLE_SHIFT: u32 = 4;
const HEX_LOW_NIBBLE_MAX: u8 = 0x0F;
const NIBBLE_SWAR_LANES: usize = 8;
const SWAR_LSB_MASK: u64 = 0x0101_0101_0101_0101;
const SWAR_MSB_MASK: u64 = 0x8080_8080_8080_8080;
const NIBBLE_CANCEL_BLOCK_BYTES: usize = 4096;
const HEX_PAIR_STRIDE: usize = 2;
const HEX_ESCAPE_LEN: usize = 4;
const REGEX_PREFIX_LEN: usize = 5;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Result of one bounded search step inside a chunk haystack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchStep {
    Found(usize, usize),
    None,
    Cancelled,
    TimedOut,
}

/// Unified compiled matcher shared by single-slot, multi-slot, CLI, MCP, and TUI search.
#[derive(Debug, Clone)]
pub enum CompiledSearchMatcher {
    Regex(Regex),
    MaskedHex(MaskedHexPattern),
}

impl CompiledSearchMatcher {
    /// Minimum chunk overlap bytes required so matches never split across chunk boundaries.
    #[inline]
    pub fn min_overlap_bytes(&self) -> usize {
        match self {
            Self::Regex(_) => 0,
            Self::MaskedHex(pat) => pat.len().saturating_sub(1),
        }
    }

    /// Returns true if `haystack` contains at least one match anywhere.
    pub fn is_match(&self, haystack: &[u8]) -> bool {
        let never_cancel = AtomicBool::new(false);
        matches!(
            self.find_in_range(haystack, 0, haystack.len(), &never_cancel, None),
            MatchStep::Found(_, _)
        )
    }

    /// Finds the next match starting in `[start_local, accept_end_local)` inside `haystack`,
    /// checking cancellation/deadline periodically on long scans.
    pub fn find_in_range(
        &self,
        haystack: &[u8],
        start_local: usize,
        accept_end_local: usize,
        cancel_token: &AtomicBool,
        deadline: Option<Instant>,
    ) -> MatchStep {
        match self {
            Self::Regex(re) => {
                if start_local > haystack.len() || start_local >= accept_end_local {
                    return MatchStep::None;
                }
                match re.find_at(haystack, start_local) {
                    Some(m) if m.start() < accept_end_local => MatchStep::Found(m.start(), m.end()),
                    _ => MatchStep::None,
                }
            }
            Self::MaskedHex(pat) => {
                pat.find_in_range(haystack, start_local, accept_end_local, cancel_token, deadline)
            }
        }
    }
}

#[derive(Debug, Clone)]
enum HexAnchor {
    ExactRun {
        offset: usize,
        finder: Regex,
    },
    NibbleByte {
        offset: usize,
        value: u8,
        mask: u8,
    },
}

/// Compiled masked hex byte pattern with SIMD/SWAR anchor acceleration.
#[derive(Debug, Clone)]
pub struct MaskedHexPattern {
    len: usize,
    verify_ops: Vec<(usize, u8, u8)>,
    anchor: HexAnchor,
    normalized: String,
    has_wildcards: bool,
}

impl MaskedHexPattern {
    /// Parses a strict masked hex pattern (`QueryMode::Hex`).
    pub fn parse_strict(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(Error::InvalidOperation(
                "Hex query cannot be empty".to_string(),
            ));
        }
        let tokens = split_hex_tokens(trimmed);
        if tokens.is_empty() {
            return Err(Error::InvalidOperation(
                "Hex query cannot be empty".to_string(),
            ));
        }
        let mut values = Vec::new();
        let mut masks = Vec::new();
        for token in tokens {
            parse_strict_token(token, &mut values, &mut masks)?;
        }
        Self::from_parts(values, masks)
    }

    /// Parses an exact byte slice into a zero-wildcard `MaskedHexPattern`.
    pub fn from_exact_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::InvalidOperation(
                "Hex query cannot be empty".to_string(),
            ));
        }
        if bytes.len() > MAX_HEX_PATTERN_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Hex pattern exceeds maximum length of {} bytes",
                MAX_HEX_PATTERN_BYTES
            )));
        }
        let masks = vec![HEX_EXACT_MASK; bytes.len()];
        Self::from_parts(bytes.to_vec(), masks)
    }

    /// Parses a pure `\xHH`/`\x??`/`\x4?`/`\x?5` sequence (used by `QueryMode::Auto`).
    pub fn parse_backslash_wildcard_sequence(raw: &str) -> Result<Self> {
        let bytes = raw.trim().as_bytes();
        if bytes.len() / HEX_ESCAPE_LEN > MAX_HEX_PATTERN_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Hex pattern exceeds maximum length of {} bytes",
                MAX_HEX_PATTERN_BYTES
            )));
        }
        let mut values = Vec::new();
        let mut masks = Vec::new();
        let mut idx = 0usize;
        while idx < bytes.len() {
            if idx + HEX_ESCAPE_LEN > bytes.len()
                || bytes[idx] != b'\\'
                || (bytes[idx + 1] != b'x' && bytes[idx + 1] != b'X')
            {
                return Err(Error::InvalidOperation(
                    "Invalid \\x hex escape sequence".to_string(),
                ));
            }
            let hi = bytes[idx + HEX_PAIR_STRIDE] as char;
            let lo = bytes[idx + HEX_PAIR_STRIDE + 1] as char;
            let (v, m) = parse_hex_nibble_pair(hi, lo)?;
            values.push(v);
            masks.push(m);
            if values.len() > MAX_HEX_PATTERN_BYTES {
                return Err(Error::InvalidOperation(format!(
                    "Hex pattern exceeds maximum length of {} bytes",
                    MAX_HEX_PATTERN_BYTES
                )));
            }
            idx += HEX_ESCAPE_LEN;
        }
        Self::from_parts(values, masks)
    }

    fn from_parts(values: Vec<u8>, masks: Vec<u8>) -> Result<Self> {
        if values.is_empty() {
            return Err(Error::InvalidOperation(
                "Hex query cannot be empty".to_string(),
            ));
        }
        if !masks.iter().any(|&m| m != 0) {
            return Err(Error::InvalidOperation(
                "Hex pattern must contain at least one concrete hex nibble".to_string(),
            ));
        }
        let has_wildcards = masks.iter().any(|&m| m != HEX_EXACT_MASK);
        let normalized = format_normalized(&values, &masks);
        let (anchor, skip_range) = build_anchor(&values, &masks)?;
        let verify_ops = build_verify_ops(&values, &masks, skip_range);
        let len = values.len();
        Ok(Self {
            len,
            verify_ops,
            anchor,
            normalized,
            has_wildcards,
        })
    }

    /// Pattern length in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns true if pattern is empty (always false for constructed patterns).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns true if any byte has a wildcard or partial-nibble mask.
    #[inline]
    pub fn has_wildcards(&self) -> bool {
        self.has_wildcards
    }

    /// Canonical lowercase space-separated representation (e.g. `"48 8b ?? 4? c3"`).
    #[inline]
    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    /// Returns the exact-byte literal regex when `has_wildcards() == false`.
    pub fn exact_regex(&self) -> Option<Regex> {
        if self.has_wildcards {
            return None;
        }
        match &self.anchor {
            HexAnchor::ExactRun { offset: 0, finder } => Some(finder.clone()),
            _ => None,
        }
    }

    /// Verifies a slice of exact length `self.len()` against all non-anchor masks.
    #[inline]
    fn verify_candidate(&self, candidate: &[u8]) -> bool {
        for &(idx, val, mask) in &self.verify_ops {
            if (candidate[idx] & mask) != val {
                return false;
            }
        }
        true
    }

    /// Finds the next match starting in `[start_local, accept_end_local)`.
    pub fn find_in_range(
        &self,
        haystack: &[u8],
        start_local: usize,
        accept_end_local: usize,
        cancel_token: &AtomicBool,
        deadline: Option<Instant>,
    ) -> MatchStep {
        let pat_len = self.len;
        if pat_len == 0 || start_local >= accept_end_local || start_local >= haystack.len() {
            return MatchStep::None;
        }
        let slice_end = haystack
            .len()
            .min(accept_end_local.saturating_add(pat_len.saturating_sub(1)));
        let bounded = &haystack[..slice_end];
        if bounded.len() < pat_len {
            return MatchStep::None;
        }
        match &self.anchor {
            HexAnchor::ExactRun { offset, finder } => self.find_exact_anchored(
                bounded,
                start_local,
                *offset,
                finder,
                cancel_token,
                deadline,
            ),
            HexAnchor::NibbleByte {
                offset,
                value,
                mask,
            } => self.find_nibble_anchored(
                bounded,
                start_local,
                *offset,
                *value,
                *mask,
                cancel_token,
                deadline,
            ),
        }
    }

    fn find_exact_anchored(
        &self,
        bounded: &[u8],
        start_local: usize,
        anchor_offset: usize,
        finder: &Regex,
        cancel_token: &AtomicBool,
        deadline: Option<Instant>,
    ) -> MatchStep {
        let pat_len = self.len;
        let tail_after_anchor = pat_len - anchor_offset;
        let Some(max_hit) = bounded.len().checked_sub(tail_after_anchor) else {
            return MatchStep::None;
        };
        let Some(mut search_pos) = start_local.checked_add(anchor_offset) else {
            return MatchStep::None;
        };
        let mut retries: usize = 0;

        while search_pos <= max_hit {
            if let Some(stop) = check_interrupt(retries, cancel_token, deadline) {
                return stop;
            }
            let Some(m) = finder.find_at(bounded, search_pos) else {
                return MatchStep::None;
            };
            let hit = m.start();
            if hit > max_hit {
                return MatchStep::None;
            }
            let cand = hit - anchor_offset;
            if self.verify_candidate(&bounded[cand..cand + pat_len]) {
                return MatchStep::Found(cand, cand + pat_len);
            }
            retries = retries.saturating_add(1);
            search_pos = hit.saturating_add(1);
        }
        MatchStep::None
    }

    #[allow(clippy::too_many_arguments)]
    fn find_nibble_anchored(
        &self,
        bounded: &[u8],
        start_local: usize,
        anchor_offset: usize,
        anchor_val: u8,
        anchor_mask: u8,
        cancel_token: &AtomicBool,
        deadline: Option<Instant>,
    ) -> MatchStep {
        let pat_len = self.len;
        let tail_after_anchor = pat_len - anchor_offset;
        let Some(max_hit) = bounded.len().checked_sub(tail_after_anchor) else {
            return MatchStep::None;
        };
        let Some(mut pos) = start_local.checked_add(anchor_offset) else {
            return MatchStep::None;
        };
        let mask_splat = u64::from_le_bytes([anchor_mask; NIBBLE_SWAR_LANES]);
        let val_splat = u64::from_le_bytes([anchor_val; NIBBLE_SWAR_LANES]);
        let mut next_check = pos.saturating_add(NIBBLE_CANCEL_BLOCK_BYTES);

        while pos <= max_hit {
            if pos >= next_check {
                if let Some(stop) = check_interrupt(0, cancel_token, deadline) {
                    return stop;
                }
                next_check = pos.saturating_add(NIBBLE_CANCEL_BLOCK_BYTES);
            }
            if pos + NIBBLE_SWAR_LANES <= max_hit + 1 {
                let mut lane = [0u8; NIBBLE_SWAR_LANES];
                lane.copy_from_slice(&bounded[pos..pos + NIBBLE_SWAR_LANES]);
                let word = u64::from_le_bytes(lane);
                let x = (word & mask_splat) ^ val_splat;
                let has_zero = x.wrapping_sub(SWAR_LSB_MASK) & !x & SWAR_MSB_MASK;
                if has_zero == 0 {
                    pos += NIBBLE_SWAR_LANES;
                    continue;
                }
                pos += (has_zero.trailing_zeros() / u8::BITS) as usize;
            }
            if (bounded[pos] & anchor_mask) == anchor_val {
                let cand = pos - anchor_offset;
                if self.verify_candidate(&bounded[cand..cand + pat_len]) {
                    return MatchStep::Found(cand, cand + pat_len);
                }
            }
            pos += 1;
        }
        MatchStep::None
    }
}

/// Checks if a query in `QueryMode::Auto` is a safe space-separated masked hex pattern.
///
/// Requires `>= 2` whitespace-separated 2-char tokens in `[0-9a-fA-F?]`, at least one
/// wildcard `?`, and at least one concrete 2-hex-digit byte `[0-9a-fA-F]{2}` (prevents
/// hijacking text regexes like `a? b?`, `0? 1?`, `ab ?`, or `??`).
pub fn is_auto_masked_hex(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut count = 0usize;
    let mut has_wildcard = false;
    let mut has_concrete_byte = false;
    for part in trimmed.split_whitespace() {
        if part.len() != HEX_PAIR_STRIDE {
            return false;
        }
        let mut all_hex = true;
        for ch in part.chars() {
            if ch == '?' {
                has_wildcard = true;
                all_hex = false;
            } else if !ch.is_ascii_hexdigit() {
                return false;
            }
        }
        if all_hex {
            has_concrete_byte = true;
        }
        count += 1;
    }
    count >= HEX_PAIR_STRIDE && has_wildcard && has_concrete_byte
}

/// Returns true if `s` consists solely of `\xHH`/`\x??`/`\x4?`/`\x?5` tokens with
/// at least one wildcard `?` and at least one concrete hex nibble.
pub fn is_auto_backslash_masked_hex(s: &str) -> bool {
    let bytes = s.trim().as_bytes();
    if bytes.len() < HEX_ESCAPE_LEN || !bytes.len().is_multiple_of(HEX_ESCAPE_LEN) {
        return false;
    }
    let mut has_wildcard = false;
    let mut has_hex = false;
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] != b'\\' || (bytes[idx + 1] != b'x' && bytes[idx + 1] != b'X') {
            return false;
        }
        let h1 = bytes[idx + HEX_PAIR_STRIDE] as char;
        let h2 = bytes[idx + HEX_PAIR_STRIDE + 1] as char;
        for ch in [h1, h2] {
            if ch == '?' {
                has_wildcard = true;
            } else if ch.is_ascii_hexdigit() {
                has_hex = true;
            } else {
                return false;
            }
        }
        idx += HEX_ESCAPE_LEN;
    }
    has_wildcard && has_hex
}

/// Compiles a literal byte slice into an un-anchored SIMD `regex::bytes::Regex`.
pub(crate) fn compile_exact_bytes_regex(bytes: &[u8]) -> Result<Regex> {
    let mut pattern = String::with_capacity(REGEX_PREFIX_LEN + bytes.len() * HEX_ESCAPE_LEN);
    pattern.push_str("(?-u)");
    for &byte in bytes {
        pattern.push_str("\\x");
        pattern.push(HEX_DIGITS[usize::from(byte >> HEX_NIBBLE_SHIFT)] as char);
        pattern.push(HEX_DIGITS[usize::from(byte & HEX_LOW_NIBBLE_MAX)] as char);
    }
    Ok(Regex::new(&pattern)?)
}

#[inline]
fn check_interrupt(
    counter: usize,
    cancel_token: &AtomicBool,
    deadline: Option<Instant>,
) -> Option<MatchStep> {
    if (counter & SEARCH_CANCEL_CHECK_MASK) != 0 {
        return None;
    }
    if cancel_token.load(Ordering::Relaxed) {
        return Some(MatchStep::Cancelled);
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return Some(MatchStep::TimedOut);
    }
    None
}

/// Splits a strict hex query on delimiters (whitespace, `:`, `,`) AND before `\x`/`\X`
/// while preserving `\x`/`\X` on its token so bare `\x` or odd `\x?` is rejected.
fn split_hex_tokens(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    for seg in raw.split(|c: char| c.is_whitespace() || c == ':' || c == ',') {
        if seg.is_empty() {
            continue;
        }
        let bytes = seg.as_bytes();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            let is_esc = bytes[i] == b'\\'
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X');
            if is_esc && i > start {
                tokens.push(&seg[start..i]);
                start = i;
            }
            i += 1;
        }
        if start < seg.len() {
            tokens.push(&seg[start..]);
        }
    }
    tokens
}

fn parse_strict_token(token: &str, values: &mut Vec<u8>, masks: &mut Vec<u8>) -> Result<()> {
    if token == "?" {
        if values.len() >= MAX_HEX_PATTERN_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Hex pattern exceeds maximum length of {} bytes",
                MAX_HEX_PATTERN_BYTES
            )));
        }
        values.push(0);
        masks.push(0);
        return Ok(());
    }
    let stripped = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .or_else(|| token.strip_prefix(r"\x"))
        .or_else(|| token.strip_prefix(r"\X"))
        .unwrap_or(token);
    if let Some(bad) = stripped.chars().find(|c| !c.is_ascii()) {
        return Err(Error::InvalidOperation(format!(
            "Invalid hex character '{}' in query",
            bad
        )));
    }
    if stripped.is_empty() || !stripped.len().is_multiple_of(HEX_PAIR_STRIDE) {
        return Err(Error::InvalidOperation(format!(
            "Hex token '{}' must contain a non-empty even number of hex/wildcard characters",
            token
        )));
    }
    let added = stripped.len() / HEX_PAIR_STRIDE;
    if values.len().saturating_add(added) > MAX_HEX_PATTERN_BYTES {
        return Err(Error::InvalidOperation(format!(
            "Hex pattern exceeds maximum length of {} bytes",
            MAX_HEX_PATTERN_BYTES
        )));
    }
    for pair in stripped.as_bytes().as_chunks::<HEX_PAIR_STRIDE>().0 {
        let (v, m) = parse_hex_nibble_pair(pair[0] as char, pair[1] as char)?;
        values.push(v);
        masks.push(m);
    }
    Ok(())
}

fn parse_hex_nibble_pair(hi: char, lo: char) -> Result<(u8, u8)> {
    let (hi_val, hi_mask) = parse_nibble(hi, true)?;
    let (lo_val, lo_mask) = parse_nibble(lo, false)?;
    Ok((hi_val | lo_val, hi_mask | lo_mask))
}

fn parse_nibble(ch: char, is_high: bool) -> Result<(u8, u8)> {
    if ch == '?' {
        return Ok((0, 0));
    }
    let digit = ch.to_digit(HEX_RADIX).ok_or_else(|| {
        Error::InvalidOperation(format!("Invalid hex character '{}' in query", ch))
    })? as u8;
    if is_high {
        Ok((digit << HEX_NIBBLE_SHIFT, HEX_HIGH_NIBBLE_MASK))
    } else {
        Ok((digit, HEX_LOW_NIBBLE_MASK))
    }
}

fn format_normalized(values: &[u8], masks: &[u8]) -> String {
    let mut out = String::with_capacity(values.len() * (HEX_PAIR_STRIDE + 1));
    for (idx, (&val, &mask)) in values.iter().zip(masks.iter()).enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        push_nibble_char(
            &mut out,
            (val >> HEX_NIBBLE_SHIFT) & HEX_LOW_NIBBLE_MAX,
            (mask & HEX_HIGH_NIBBLE_MASK) != 0,
        );
        push_nibble_char(
            &mut out,
            val & HEX_LOW_NIBBLE_MAX,
            (mask & HEX_LOW_NIBBLE_MASK) != 0,
        );
    }
    out
}

fn push_nibble_char(out: &mut String, nibble: u8, concrete: bool) {
    if !concrete {
        out.push('?');
        return;
    }
    out.push(HEX_DIGITS[usize::from(nibble & HEX_LOW_NIBBLE_MAX)] as char);
}

fn count_padding_bytes(slice: &[u8]) -> usize {
    slice.iter().filter(|&&b| b == 0 || b == HEX_EXACT_MASK).count()
}

fn find_best_exact_run(values: &[u8], masks: &[u8]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize, usize)> = None; // (start, len, pad_count)
    let mut idx = 0usize;
    while idx < masks.len() {
        if masks[idx] != HEX_EXACT_MASK {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < masks.len() && masks[idx] == HEX_EXACT_MASK {
            idx += 1;
        }
        let len = idx - start;
        let pads = count_padding_bytes(&values[start..idx]);
        let replace = match best {
            None => true,
            Some((_, best_len, best_pads)) => len > best_len || (len == best_len && pads < best_pads),
        };
        if replace {
            best = Some((start, len, pads));
        }
    }
    best.map(|(s, l, _)| (s, l))
}

fn select_best_nibble_anchor(values: &[u8], masks: &[u8]) -> (usize, u8, u8) {
    let mut fallback = (0usize, 0u8, 0u8);
    let mut found_any = false;
    for (idx, (&val, &mask)) in values.iter().zip(masks.iter()).enumerate() {
        if mask == 0 {
            continue;
        }
        if !found_any {
            fallback = (idx, val, mask);
            found_any = true;
        }
        let nib = if mask == HEX_HIGH_NIBBLE_MASK {
            val >> HEX_NIBBLE_SHIFT
        } else {
            val & HEX_LOW_NIBBLE_MAX
        };
        if nib != 0 && nib != HEX_LOW_NIBBLE_MAX {
            return (idx, val, mask);
        }
    }
    fallback
}

fn build_anchor(values: &[u8], masks: &[u8]) -> Result<(HexAnchor, std::ops::Range<usize>)> {
    if let Some((start, len)) = find_best_exact_run(values, masks) {
        let finder = compile_exact_bytes_regex(&values[start..start + len])?;
        return Ok((
            HexAnchor::ExactRun {
                offset: start,
                finder,
            },
            start..start + len,
        ));
    }
    let (offset, value, mask) = select_best_nibble_anchor(values, masks);
    Ok((
        HexAnchor::NibbleByte {
            offset,
            value,
            mask,
        },
        offset..offset + 1,
    ))
}

fn build_verify_ops(
    values: &[u8],
    masks: &[u8],
    skip: std::ops::Range<usize>,
) -> Vec<(usize, u8, u8)> {
    let mut ops = Vec::new();
    for (idx, (&val, &mask)) in values.iter().zip(masks.iter()).enumerate() {
        if mask != 0 && !skip.contains(&idx) {
            ops.push((idx, val, mask));
        }
    }
    ops
}
