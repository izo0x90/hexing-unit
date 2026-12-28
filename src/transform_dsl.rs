//! Quote-aware transform DSL & key parsers for `derived://` pipelines (Stage 3B).
//!
//! Core headless module shared by `transform`, `cli_transform`, `mcp_transform`, and `ui_transform`.

use crate::buffered_file::size::parse_offset_or_size;
use crate::config::MAX_DERIVED_SLOT_LABEL_BYTES;
use crate::transform::{
    ParsedTuiDerive, TransformStep, HARD_MAX_DERIVED_INPUT_BYTES, MAX_TRANSFORM_STEPS,
    MAX_XOR_KEY_BYTES,
};
use crate::{Error, Result};

const HEX_RADIX: u32 = 16;
const HEX_NIBBLE_SHIFT: u8 = 4;
const HEX_PAIR_LEN: usize = 2;
const HEX_PREFIX_LEN: usize = 2;
const MIN_QUOTED_LEN: usize = 2;
const MAX_BIT_ROTATE: u8 = 7;

/// Parses a hex XOR key: strips ASCII whitespace, strips at most one leading `0x`/`0X`,
/// requires non-empty even hex digits, and enforces `<= MAX_XOR_KEY_BYTES`.
pub fn parse_hex_key(raw: &str) -> Result<Vec<u8>> {
    let max_compact = MAX_XOR_KEY_BYTES * HEX_PAIR_LEN + HEX_PREFIX_LEN;
    let mut compact = String::new();
    let init_cap = raw.len().min(max_compact);
    compact
        .try_reserve(init_cap)
        .map_err(|_| Error::InvalidOperation("Failed to allocate XOR hex buffer".to_string()))?;
    for ch in raw.chars() {
        if !ch.is_ascii_whitespace() {
            if !ch.is_ascii() {
                return Err(Error::InvalidOperation(
                    "XOR hex key must contain ASCII hex digits only".to_string(),
                ));
            }
            if compact.len() >= max_compact {
                return Err(Error::InvalidOperation(format!(
                    "XOR key exceeds maximum length of {} bytes",
                    MAX_XOR_KEY_BYTES
                )));
            }
            compact.push(ch);
        }
    }
    let stripped = compact
        .strip_prefix("0x")
        .or_else(|| compact.strip_prefix("0X"))
        .unwrap_or(&compact);
    if stripped.is_empty() {
        return Err(Error::InvalidOperation("XOR hex key cannot be empty".to_string()));
    }
    if !stripped.len().is_multiple_of(HEX_PAIR_LEN) {
        return Err(Error::InvalidOperation(
            "XOR hex key must contain an even number of ASCII hex digits".to_string(),
        ));
    }
    let byte_len = stripped.len() / HEX_PAIR_LEN;
    if byte_len > MAX_XOR_KEY_BYTES {
        return Err(Error::InvalidOperation(format!(
            "XOR key exceeds maximum length of {} bytes",
            MAX_XOR_KEY_BYTES
        )));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(byte_len)
        .map_err(|_| Error::InvalidOperation("Failed to allocate XOR key buffer".to_string()))?;
    for pair in stripped.as_bytes().as_chunks::<HEX_PAIR_LEN>().0 {
        let hi = hex_nibble_value(pair[0])?;
        let lo = hex_nibble_value(pair[1])?;
        out.push((hi << HEX_NIBBLE_SHIFT) | lo);
    }
    Ok(out)
}

fn format_invalid_byte(b: u8) -> String {
    if b.is_ascii_graphic() || b == b' ' {
        format!("'{}'", b as char)
    } else {
        format!("0x{:02x}", b)
    }
}

pub(crate) fn hex_nibble_value(b: u8) -> Result<u8> {
    (b as char).to_digit(HEX_RADIX).map(|d| d as u8).ok_or_else(|| {
        Error::InvalidOperation(format!("Invalid hex character {}", format_invalid_byte(b)))
    })
}

/// Validates a non-empty UTF-8 XOR key against `MAX_XOR_KEY_BYTES`.
pub fn parse_utf8_key(raw: &str) -> Result<Vec<u8>> {
    if raw.is_empty() {
        return Err(Error::InvalidOperation("XOR UTF-8 key cannot be empty".to_string()));
    }
    if raw.len() > MAX_XOR_KEY_BYTES {
        return Err(Error::InvalidOperation(format!(
            "XOR key exceeds maximum length of {} bytes",
            MAX_XOR_KEY_BYTES
        )));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(raw.len())
        .map_err(|_| Error::InvalidOperation("Failed to allocate XOR key buffer".to_string()))?;
    out.extend_from_slice(raw.as_bytes());
    Ok(out)
}

/// Unescapes a double-quoted payload (`\"`, `\\`, `\n`, `\r`, `\t`, `\xHH`) into raw bytes.
/// Strictly requires a single closing unescaped `"` with no trailing bytes after it.
fn unescape_quoted_utf8_key(quoted: &str) -> Result<Vec<u8>> {
    let bytes = quoted.as_bytes();
    if bytes.len() < MIN_QUOTED_LEN || bytes[0] != b'"' {
        return Err(Error::InvalidOperation("Unterminated double quote in xor-utf8 key".to_string()));
    }
    let mut out = Vec::new();
    let mut i = 1usize;
    let mut closed_at: Option<usize> = None;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            closed_at = Some(i);
            break;
        }
        if out.len() >= MAX_XOR_KEY_BYTES {
            return Err(Error::InvalidOperation(format!(
                "XOR key exceeds maximum length of {} bytes",
                MAX_XOR_KEY_BYTES
            )));
        }
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        if i + 1 >= bytes.len() {
            return Err(Error::InvalidOperation("Unterminated escape in quoted key".to_string()));
        }
        i = decode_escape_at(bytes, i + 1, &mut out)?;
    }
    let Some(end_idx) = closed_at else {
        return Err(Error::InvalidOperation("Unterminated double quote in xor-utf8 key".to_string()));
    };
    if end_idx + 1 != bytes.len() {
        return Err(Error::InvalidOperation(
            "Unexpected trailing characters after closing quote in xor-utf8 key".to_string(),
        ));
    }
    if out.is_empty() {
        return Err(Error::InvalidOperation("XOR key cannot be empty".to_string()));
    }
    Ok(out)
}

fn decode_escape_at(bytes: &[u8], idx: usize, out: &mut Vec<u8>) -> Result<usize> {
    match bytes[idx] {
        b'"' => { out.push(b'"'); Ok(idx + 1) }
        b'\\' => { out.push(b'\\'); Ok(idx + 1) }
        b'n' => { out.push(b'\n'); Ok(idx + 1) }
        b'r' => { out.push(b'\r'); Ok(idx + 1) }
        b't' => { out.push(b'\t'); Ok(idx + 1) }
        b'x' | b'X' => {
            if idx + HEX_PAIR_LEN >= bytes.len() {
                return Err(Error::InvalidOperation("Incomplete \\xHH escape in quoted key".to_string()));
            }
            let hi = hex_nibble_value(bytes[idx + 1])?;
            let lo = hex_nibble_value(bytes[idx + HEX_PAIR_LEN])?;
            out.push((hi << HEX_NIBBLE_SHIFT) | lo);
            Ok(idx + HEX_PAIR_LEN + 1)
        }
        other => Err(Error::InvalidOperation(format!(
            "Unsupported escape \\{} in quoted key",
            format_invalid_byte(other)
        ))),
    }
}

/// Parses a single CLI `--step` specification (preserves raw `xor-utf8:` payload verbatim).
pub fn parse_step_spec(raw: &str) -> Result<TransformStep> {
    parse_step_spec_inner(raw, false)
}

fn parse_tui_step_spec(raw: &str) -> Result<TransformStep> {
    parse_step_spec_inner(raw.trim(), true)
}

fn parse_step_spec_inner(raw: &str, allow_quoted_utf8: bool) -> Result<TransformStep> {
    let lead = raw.trim_start();
    if lead.is_empty() {
        return Err(Error::InvalidOperation("Transform step cannot be empty".to_string()));
    }
    if let Some(arg) = strip_prefix_case_insensitive(lead, "xor-utf8:") {
        let key = if allow_quoted_utf8 && arg.starts_with('"') {
            unescape_quoted_utf8_key(arg)?
        } else {
            parse_utf8_key(arg)?
        };
        return Ok(TransformStep::Xor { key });
    }
    let trimmed = lead.trim_end();
    if trimmed.contains('|') {
        return Err(Error::InvalidOperation(
            "Step contains '|'; use repeated --step flags (CLI) or separate pipeline steps"
                .to_string(),
        ));
    }
    if let Some((op, arg)) = trimmed.split_once(':') {
        return parse_parameterized_step(&op.to_ascii_lowercase(), arg);
    }
    parse_zero_arg_step(&trimmed.to_ascii_lowercase())
}

fn strip_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_zero_arg_step(op: &str) -> Result<TransformStep> {
    match op {
        "slice" => Ok(TransformStep::Slice),
        "zlib" => Ok(TransformStep::Zlib),
        "gzip" => Ok(TransformStep::Gzip),
        "deflate" => Ok(TransformStep::Deflate),
        "base64" => Ok(TransformStep::Base64 { url_safe: false, ignore_whitespace: true }),
        "base64-url" => Ok(TransformStep::Base64 { url_safe: true, ignore_whitespace: true }),
        "base64-strict" => Ok(TransformStep::Base64 { url_safe: false, ignore_whitespace: false }),
        "base64-url-strict" => Ok(TransformStep::Base64 { url_safe: true, ignore_whitespace: false }),
        "hex" | "hex_decode" => Ok(TransformStep::HexDecode),
        _ => Err(Error::InvalidOperation(format!(
            "Unknown transform step '{}' (expected slice, xor:<hex>, xor-utf8:<str>, rot:<n>, rot-ascii:<n>, rol:<1..7>, ror:<1..7>, zlib, gzip, deflate, base64[-url][-strict], hex_decode)",
            op
        ))),
    }
}

fn parse_parameterized_step(op: &str, arg: &str) -> Result<TransformStep> {
    match op {
        "xor" | "xor-hex" => Ok(TransformStep::Xor { key: parse_hex_key(arg)? }),
        "rot" => Ok(TransformStep::Rot { shift: parse_rot_shift(arg)?, ascii_only: false }),
        "rot-ascii" => Ok(TransformStep::Rot { shift: parse_rot_shift(arg)?, ascii_only: true }),
        "rol" => Ok(TransformStep::Rol { bits: parse_bit_rotate(arg)? }),
        "ror" => Ok(TransformStep::Ror { bits: parse_bit_rotate(arg)? }),
        _ => Err(Error::InvalidOperation(format!(
            "Unknown parameterized transform step '{}:{}'",
            op, arg
        ))),
    }
}

fn parse_rot_shift(arg: &str) -> Result<i16> {
    arg.trim().parse::<i16>().map_err(|_| {
        Error::InvalidOperation(format!(
            "Invalid rot shift '{}' (expected integer in {}..={})",
            arg.trim(),
            i16::MIN,
            i16::MAX
        ))
    })
}

fn parse_bit_rotate(arg: &str) -> Result<u8> {
    let bits = arg.trim().parse::<u8>().map_err(|_| {
        Error::InvalidOperation(format!(
            "Invalid bit rotate '{}' (expected integer 1..={})",
            arg.trim(),
            MAX_BIT_ROTATE
        ))
    })?;
    if !(1..=MAX_BIT_ROTATE).contains(&bits) {
        return Err(Error::InvalidOperation(format!(
            "Bit rotate '{}' must be between 1 and {}",
            bits, MAX_BIT_ROTATE
        )));
    }
    Ok(bits)
}

/// Parses a quote-aware TUI `gt` modal command into range + pipeline + optional `@label`.
pub fn parse_tui_derive_input(raw: &str, cursor: u64) -> Result<ParsedTuiDerive> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidOperation(
            "Enter [+len | off+len | off..end] [step | step ...] [@label]".to_string(),
        ));
    }
    let (body, label) = split_trailing_label_unquoted(trimmed)?;
    if let Some(ref lbl) = label {
        if lbl.len() > MAX_DERIVED_SLOT_LABEL_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Derived slot label exceeds {} bytes",
                MAX_DERIVED_SLOT_LABEL_BYTES
            )));
        }
    }
    let (offset, length, steps_str) = extract_tui_range_prefix(body, cursor)?;
    let steps = if steps_str.trim().is_empty() {
        vec![TransformStep::Slice]
    } else {
        parse_pipe_separated_steps(steps_str)?
    };
    Ok(ParsedTuiDerive { offset, length, steps, label })
}

fn split_trailing_label_unquoted(s: &str) -> Result<(&str, Option<String>)> {
    let bytes = s.as_bytes();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut last_ws_at: Option<usize> = None;

    for (idx, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped { escaped = false; }
            else if b == b'\\' { escaped = true; }
            else if b == b'"' { in_quotes = false; }
            continue;
        }
        if b == b'"' {
            in_quotes = true;
            continue;
        }
        if b == b'@' && idx > 0 && bytes[idx - 1].is_ascii_whitespace() {
            last_ws_at = Some(idx);
        }
    }
    if in_quotes {
        return Err(Error::InvalidOperation("Unterminated double quote in derive input".to_string()));
    }
    let Some(at_idx) = last_ws_at else {
        return Ok((s, None));
    };
    let candidate = &s[at_idx + 1..];
    if candidate.is_empty() || candidate.contains('|') || candidate.chars().any(char::is_whitespace) {
        return Ok((s, None));
    }
    Ok((s[..at_idx].trim_end(), Some(candidate.to_string())))
}

fn extract_tui_range_prefix(body: &str, cursor: u64) -> Result<(u64, Option<u64>, &str)> {
    let first_end = find_unquoted_token_end(body);
    let first_tok = &body[..first_end];
    let rest = body[first_end..].trim_start();

    if looks_like_range_token(first_tok) {
        let (off, len) = parse_tui_range_token(first_tok, cursor)?;
        return Ok((off, len, rest));
    }
    if !first_tok.contains(':')
        && parse_offset_or_size(first_tok).is_ok()
        && (rest.starts_with('+') || rest.starts_with(".."))
    {
        return Err(Error::InvalidOperation(
            "Do not put spaces around '+' or '..' in range (use e.g. 0x40+256 or 0x40..0x140)"
                .to_string(),
        ));
    }
    Ok((cursor, None, body))
}

fn find_unquoted_token_end(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped { escaped = false; }
            else if b == b'\\' { escaped = true; }
            else if b == b'"' { in_quotes = false; }
            continue;
        }
        if b == b'"' {
            in_quotes = true;
        } else if b.is_ascii_whitespace() || b == b'|' {
            return idx;
        }
    }
    s.len()
}

fn looks_like_range_token(tok: &str) -> bool {
    if tok.is_empty() || tok.contains(':') {
        return false;
    }
    tok.starts_with('+') || tok.contains('+') || tok.contains("..")
}

fn parse_tui_range_token(tok: &str, cursor: u64) -> Result<(u64, Option<u64>)> {
    if let Some(len_str) = tok.strip_prefix('+') {
        let len = parse_positive_input_len(len_str)?;
        if cursor.checked_add(len).is_none() {
            return Err(Error::InvalidOperation("Range offset + length overflows u64".to_string()));
        }
        return Ok((cursor, Some(len)));
    }
    if let Some((start_s, end_s)) = tok.split_once("..") {
        let start = parse_offset_or_size(start_s)
            .map_err(|e| Error::InvalidOperation(format!("Invalid range start '{}': {}", start_s, e)))?;
        if end_s.is_empty() {
            return Ok((start, None));
        }
        let end = parse_offset_or_size(end_s)
            .map_err(|e| Error::InvalidOperation(format!("Invalid range end '{}': {}", end_s, e)))?;
        if end <= start {
            return Err(Error::InvalidOperation(format!(
                "Range end (0x{:x}) must be greater than start (0x{:x})",
                end, start
            )));
        }
        let len = end - start;
        validate_explicit_input_len(len)?;
        return Ok((start, Some(len)));
    }
    if let Some((off_s, len_s)) = tok.split_once('+') {
        let off = parse_offset_or_size(off_s)
            .map_err(|e| Error::InvalidOperation(format!("Invalid offset '{}': {}", off_s, e)))?;
        let len = parse_positive_input_len(len_s)?;
        if off.checked_add(len).is_none() {
            return Err(Error::InvalidOperation("Range offset + length overflows u64".to_string()));
        }
        return Ok((off, Some(len)));
    }
    Err(Error::InvalidOperation(format!("Invalid range token '{}'", tok)))
}

fn parse_positive_input_len(raw: &str) -> Result<u64> {
    let len = parse_offset_or_size(raw)
        .map_err(|e| Error::InvalidOperation(format!("Invalid length '{}': {}", raw, e)))?;
    validate_explicit_input_len(len)?;
    Ok(len)
}

/// Validates an explicit input length (`1..=HARD_MAX_DERIVED_INPUT_BYTES`).
pub fn validate_explicit_input_len(len: u64) -> Result<()> {
    if len == 0 {
        return Err(Error::InvalidOperation("length must be >= 1".to_string()));
    }
    if len > HARD_MAX_DERIVED_INPUT_BYTES as u64 {
        return Err(Error::InvalidOperation(format!(
            "length {} exceeds maximum input limit of {} bytes",
            len, HARD_MAX_DERIVED_INPUT_BYTES
        )));
    }
    Ok(())
}

fn parse_pipe_separated_steps(s: &str) -> Result<Vec<TransformStep>> {
    let raw_segments = split_unquoted_pipes(s)?;
    if raw_segments.is_empty() {
        return Err(Error::InvalidOperation("Transform pipeline cannot be empty".to_string()));
    }
    if raw_segments.len() > MAX_TRANSFORM_STEPS {
        return Err(Error::InvalidOperation(format!(
            "Transform pipeline exceeds maximum of {} steps",
            MAX_TRANSFORM_STEPS
        )));
    }
    let mut steps = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        if seg.trim().is_empty() {
            return Err(Error::InvalidOperation("Empty step around '|' separator".to_string()));
        }
        steps.push(parse_tui_step_spec(seg)?);
    }
    Ok(steps)
}

fn split_unquoted_pipes(s: &str) -> Result<Vec<&str>> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped { escaped = false; }
            else if b == b'\\' { escaped = true; }
            else if b == b'"' { in_quotes = false; }
            continue;
        }
        if b == b'"' {
            in_quotes = true;
        } else if b == b'|' {
            parts.push(&s[start..idx]);
            start = idx + 1;
        }
    }
    if in_quotes {
        return Err(Error::InvalidOperation("Unterminated double quote in pipeline".to_string()));
    }
    parts.push(&s[start..]);
    Ok(parts)
}

