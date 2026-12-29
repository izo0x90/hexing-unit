//! Greedy O(N) multi-encoding (ASCII, UTF-16LE, UTF-16BE) bounded string extractor
//! with longest-run / even-alignment shadow-duplicate suppression, O(log S) section
//! tagging, VA annotation, and zero-alloc pre-filter run scanning.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::container::ContainerInfo;
use crate::va_map::quick_offset_to_va;

pub const DEFAULT_MIN_STRING_LEN: usize = 4;
pub const MIN_STRING_LEN_FLOOR: usize = 2;
pub const MAX_MIN_STRING_LEN: usize = 128;
pub const DEFAULT_MAX_STRINGS: usize = 100;
pub const MAX_STRINGS_LIMIT: usize = 500;
pub const MAX_STRING_VALUE_CHARS: usize = 256;

const ASCII_PRINTABLE_MIN: u8 = 0x20;
const ASCII_PRINTABLE_MAX: u8 = 0x7E;
const UTF16_UNIT_BYTES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringEncoding {
    All,
    Ascii,
    Utf16Le,
    Utf16Be,
}

impl StringEncoding {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "ascii" => Ok(Self::Ascii),
            "utf16le" => Ok(Self::Utf16Le),
            "utf16be" => Ok(Self::Utf16Be),
            other => Err(format!(
                "invalid encoding '{}': expected one of all, ascii, utf16le, utf16be",
                other
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Ascii => "ascii",
            Self::Utf16Le => "utf16le",
            Self::Utf16Be => "utf16be",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StringEntry {
    pub offset: String,
    pub va: Option<String>,
    pub encoding: &'static str,
    pub byte_len: usize,
    pub section: Option<String>,
    pub value: String,
    pub value_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StringsReport {
    pub slice_offset: String,
    pub slice_bytes: usize,
    pub file_size: u64,
    pub encoding: &'static str,
    pub min_len: usize,
    pub count: usize,
    pub truncated: bool,
    pub strings: Vec<StringEntry>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawCandidate {
    pub(crate) abs_start: u64,
    pub(crate) abs_end: u64,
    pub(crate) char_count: usize,
    pub(crate) encoding: &'static str,
    pub(crate) value: String,
    pub(crate) value_truncated: bool,
}

pub(crate) struct SectionSpan<'a> {
    start: u64,
    end: u64,
    name: &'a str,
}

/// Extracts printable ASCII / UTF-16LE / UTF-16BE strings from `bytes` with strict caps.
pub fn extract_strings(
    bytes: &[u8],
    base_offset: u64,
    container: &ContainerInfo,
    encoding: StringEncoding,
    min_len: usize,
    max_strings: usize,
    filter: Option<&str>,
) -> StringsReport {
    extract_strings_with_container_base(
        bytes,
        base_offset,
        bytes.len() as u64,
        container,
        base_offset,
        encoding,
        min_len,
        max_strings,
        filter,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_strings_with_container_base(
    bytes: &[u8],
    base_offset: u64,
    file_size: u64,
    container: &ContainerInfo,
    container_base_offset: u64,
    encoding: StringEncoding,
    min_len: usize,
    max_strings: usize,
    filter: Option<&str>,
) -> StringsReport {
    let min_chars = min_len.clamp(MIN_STRING_LEN_FLOOR, MAX_MIN_STRING_LEN);
    let max_out = max_strings.clamp(1, MAX_STRINGS_LIMIT);
    let filter_bytes: Option<Vec<u8>> = filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase().into_bytes());

    let mut candidates = Vec::new();
    let mut truncated = false;
    let mut ascii_ranges: Vec<(usize, usize)> = Vec::new();
    let mut utf16_scan_limit = bytes.len();

    if matches!(encoding, StringEncoding::All | StringEncoding::Ascii) {
        let record_ranges = encoding == StringEncoding::All;
        let cutoff = scan_ascii(
            bytes,
            base_offset,
            min_chars,
            max_out,
            filter_bytes.as_deref(),
            record_ranges,
            &mut candidates,
            &mut ascii_ranges,
            &mut truncated,
        );
        if encoding == StringEncoding::All {
            utf16_scan_limit = cutoff;
        }
    }

    if !matches!(encoding, StringEncoding::Ascii) {
        let mut utf16_pool = Vec::new();
        collect_utf16_pool(
            &bytes[..utf16_scan_limit],
            base_offset,
            encoding,
            min_chars,
            max_out,
            filter_bytes.as_deref(),
            &ascii_ranges,
            &mut utf16_pool,
            &mut truncated,
        );
        resolve_utf16_shadows(utf16_pool, &mut candidates);
    }

    finalize_strings_report(
        candidates,
        base_offset,
        bytes.len(),
        file_size,
        container,
        container_base_offset,
        encoding,
        min_chars,
        max_out,
        truncated,
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_strings_report(
    mut candidates: Vec<RawCandidate>,
    base_offset: u64,
    slice_bytes: usize,
    file_size: u64,
    container: &ContainerInfo,
    container_base_offset: u64,
    encoding: StringEncoding,
    min_chars: usize,
    max_out: usize,
    mut truncated: bool,
) -> StringsReport {
    candidates.sort_by_key(|c| (c.abs_start, c.encoding));
    if candidates.len() > max_out {
        candidates.truncate(max_out);
        truncated = true;
    }
    let section_spans = build_section_spans(container);
    let entries = materialize_entries_abs(
        candidates,
        container,
        container_base_offset,
        &section_spans,
    );
    StringsReport {
        slice_offset: format!("0x{:x}", base_offset),
        slice_bytes,
        file_size,
        encoding: encoding.as_str(),
        min_len: min_chars,
        count: entries.len(),
        truncated,
        strings: entries,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_utf16_pool(
    bytes: &[u8],
    base_offset: u64,
    encoding: StringEncoding,
    min_chars: usize,
    per_pass_cap: usize,
    filter_bytes: Option<&[u8]>,
    ascii_ranges: &[(usize, usize)],
    pool: &mut Vec<RawCandidate>,
    truncated: &mut bool,
) {
    let want_le = matches!(encoding, StringEncoding::All | StringEncoding::Utf16Le);
    let want_be = matches!(encoding, StringEncoding::All | StringEncoding::Utf16Be);
    for parity in 0..UTF16_UNIT_BYTES {
        if want_le {
            scan_utf16_parity(
                bytes,
                base_offset,
                true,
                parity,
                min_chars,
                per_pass_cap,
                filter_bytes,
                ascii_ranges,
                pool,
                truncated,
            );
        }
        if want_be {
            scan_utf16_parity(
                bytes,
                base_offset,
                false,
                parity,
                min_chars,
                per_pass_cap,
                filter_bytes,
                ascii_ranges,
                pool,
                truncated,
            );
        }
    }
}

/// Resolves overlapping UTF-16LE/BE shadow duplicates in O(K log K) via a `BTreeMap` interval set:
/// 1) Strictly longer character runs win,
/// 2) Even 2-byte alignment wins equal-length ties,
/// 3) `utf16le` as final deterministic tie-breaker.
pub(crate) fn resolve_utf16_shadows(mut pool: Vec<RawCandidate>, out: &mut Vec<RawCandidate>) {
    pool.sort_by(|a, b| {
        b.char_count
            .cmp(&a.char_count)
            .then_with(|| (a.abs_start % UTF16_UNIT_BYTES as u64).cmp(&(b.abs_start % UTF16_UNIT_BYTES as u64)))
            .then_with(|| (a.encoding != "utf16le").cmp(&(b.encoding != "utf16le")))
            .then_with(|| a.abs_start.cmp(&b.abs_start))
    });
    let mut accepted: BTreeMap<u64, u64> = BTreeMap::new();
    for cand in pool {
        if overlaps_interval_tree(&accepted, cand.abs_start, cand.abs_end) {
            continue;
        }
        accepted.insert(cand.abs_start, cand.abs_end);
        out.push(cand);
    }
}

fn overlaps_interval_tree(accepted: &BTreeMap<u64, u64>, start: u64, end: u64) -> bool {
    if let Some((&prev_start, &prev_end)) = accepted.range(..end).next_back()
        && prev_start < end
        && start < prev_end
    {
        return true;
    }
    false
}

pub(crate) fn is_printable_ascii(b: u8) -> bool {
    (ASCII_PRINTABLE_MIN..=ASCII_PRINTABLE_MAX).contains(&b)
}

#[allow(clippy::too_many_arguments)]
fn scan_ascii(
    bytes: &[u8],
    base_offset: u64,
    min_chars: usize,
    max_out: usize,
    filter_bytes: Option<&[u8]>,
    record_ranges: bool,
    out: &mut Vec<RawCandidate>,
    ascii_ranges: &mut Vec<(usize, usize)>,
    truncated: &mut bool,
) -> usize {
    let mut i = 0usize;
    while i < bytes.len() {
        if !is_printable_ascii(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_printable_ascii(bytes[i]) {
            i += 1;
        }
        let end = i;
        let char_count = end - start;
        if char_count < min_chars {
            continue;
        }
        if record_ranges {
            ascii_ranges.push((start, end));
        }
        if !ascii_slice_contains_ci(&bytes[start..end], filter_bytes) {
            continue;
        }
        if out.len() >= max_out {
            *truncated = true;
            return start;
        }
        let capped_end = start.saturating_add(char_count.min(MAX_STRING_VALUE_CHARS));
        let value = bytes[start..capped_end]
            .iter()
            .map(|&b| b as char)
            .collect();
        out.push(RawCandidate {
            abs_start: base_offset.saturating_add(start as u64),
            abs_end: base_offset.saturating_add(end as u64),
            char_count,
            encoding: "ascii",
            value,
            value_truncated: char_count > MAX_STRING_VALUE_CHARS,
        });
    }
    bytes.len()
}

fn next_with_parity(min_pos: usize, parity: usize) -> usize {
    if min_pos % UTF16_UNIT_BYTES == parity {
        min_pos
    } else {
        min_pos.saturating_add(1)
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_utf16_parity(
    bytes: &[u8],
    base_offset: u64,
    little_endian: bool,
    parity: usize,
    min_chars: usize,
    per_pass_cap: usize,
    filter_bytes: Option<&[u8]>,
    ascii_ranges: &[(usize, usize)],
    out: &mut Vec<RawCandidate>,
    truncated: &mut bool,
) {
    let enc_name = if little_endian { "utf16le" } else { "utf16be" };
    let mut i = parity;
    let mut range_idx = 0usize;
    let mut pass_added = 0usize;

    while i.saturating_add(1) < bytes.len() {
        while range_idx < ascii_ranges.len() && ascii_ranges[range_idx].1 <= i {
            range_idx += 1;
        }
        if let Some(&(r_start, r_end)) = ascii_ranges.get(range_idx)
            && r_start < i.saturating_add(UTF16_UNIT_BYTES)
            && i < r_end
        {
            i = next_with_parity(r_end, parity);
            continue;
        }
        if decode_utf16_ascii_unit(bytes[i], bytes[i + 1], little_endian).is_none() {
            i += UTF16_UNIT_BYTES;
            continue;
        }
        let run_limit = ascii_ranges
            .get(range_idx)
            .map(|&(r_start, _)| r_start)
            .unwrap_or(bytes.len());
        let start = i;
        let end = find_utf16_run_end(bytes, start, run_limit, little_endian);
        i = end;
        let char_count = (end - start) / UTF16_UNIT_BYTES;
        if char_count < min_chars
            || !utf16_slice_contains_ci(&bytes[start..end], little_endian, filter_bytes)
        {
            continue;
        }
        if pass_added >= per_pass_cap {
            *truncated = true;
            break;
        }
        out.push(RawCandidate {
            abs_start: base_offset.saturating_add(start as u64),
            abs_end: base_offset.saturating_add(end as u64),
            char_count,
            encoding: enc_name,
            value: materialize_utf16_run(&bytes[start..end], little_endian),
            value_truncated: char_count > MAX_STRING_VALUE_CHARS,
        });
        pass_added += 1;
    }
}

fn find_utf16_run_end(bytes: &[u8], start: usize, limit: usize, little_endian: bool) -> usize {
    let bound = limit.min(bytes.len());
    let mut i = start;
    while i.saturating_add(1) < bound {
        if decode_utf16_ascii_unit(bytes[i], bytes[i + 1], little_endian).is_none() {
            break;
        }
        i += UTF16_UNIT_BYTES;
    }
    i
}

fn materialize_utf16_run(slice: &[u8], little_endian: bool) -> String {
    let cap_chars = (slice.len() / UTF16_UNIT_BYTES).min(MAX_STRING_VALUE_CHARS);
    let mut out = String::with_capacity(cap_chars);
    for pair in slice.as_chunks::<UTF16_UNIT_BYTES>().0.iter().take(cap_chars) {
        if let Some(ch) = decode_utf16_ascii_unit(pair[0], pair[1], little_endian) {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn decode_utf16_ascii_unit(b0: u8, b1: u8, little_endian: bool) -> Option<char> {
    let (lo, hi) = if little_endian { (b0, b1) } else { (b1, b0) };
    if hi == 0 && is_printable_ascii(lo) {
        Some(lo as char)
    } else {
        None
    }
}

pub(crate) fn ascii_slice_contains_ci(haystack: &[u8], needle_lower: Option<&[u8]>) -> bool {
    let Some(needle) = needle_lower else {
        return true;
    };
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.iter().zip(needle.iter()).all(|(&h, &n)| h.to_ascii_lowercase() == n))
}

fn utf16_slice_contains_ci(
    slice: &[u8],
    little_endian: bool,
    needle_lower: Option<&[u8]>,
) -> bool {
    let Some(needle) = needle_lower else {
        return true;
    };
    if needle.is_empty() {
        return true;
    }
    let char_len = slice.len() / UTF16_UNIT_BYTES;
    if needle.len() > char_len {
        return false;
    }
    let lo_off = usize::from(!little_endian);
    for start_ch in 0..=(char_len - needle.len()) {
        let mut matched = true;
        for (j, &n) in needle.iter().enumerate() {
            let b = slice[(start_ch + j) * UTF16_UNIT_BYTES + lo_off];
            if b.to_ascii_lowercase() != n {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

pub(crate) fn build_section_spans(container: &ContainerInfo) -> Vec<SectionSpan<'_>> {
    let mut spans: Vec<SectionSpan<'_>> = container
        .sections
        .iter()
        .filter(|s| !s.is_unbacked && s.file_size > 0)
        .map(|s| SectionSpan {
            start: s.file_offset_raw,
            end: s.file_offset_raw.saturating_add(s.file_size),
            name: s.name.as_str(),
        })
        .collect();
    spans.sort_by_key(|s| s.start);
    spans
}

fn lookup_section<'a>(spans: &[SectionSpan<'a>], rel_offset: u64) -> Option<String> {
    let idx = spans.partition_point(|s| s.start <= rel_offset);
    if idx == 0 {
        return None;
    }
    let candidate = &spans[idx - 1];
    if rel_offset < candidate.end {
        Some(candidate.name.to_string())
    } else {
        None
    }
}

pub(crate) fn materialize_entries_abs(
    candidates: Vec<RawCandidate>,
    container: &ContainerInfo,
    container_base_offset: u64,
    section_spans: &[SectionSpan<'_>],
) -> Vec<StringEntry> {
    let mut entries = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let abs_off = cand.abs_start;
        let rel_opt = abs_off.checked_sub(container_base_offset);
        let section = rel_opt.and_then(|rel| lookup_section(section_spans, rel));
        let va = rel_opt.and_then(|rel| quick_offset_to_va(container, rel));
        entries.push(StringEntry {
            offset: format!("0x{:x}", abs_off),
            va,
            encoding: cand.encoding,
            byte_len: usize::try_from(cand.abs_end.saturating_sub(cand.abs_start)).unwrap_or(0),
            section,
            value: cand.value,
            value_truncated: cand.value_truncated,
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strings_extracts_ascii_utf16le_utf16be_and_suppresses_shadow_duplicates() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"\x00\x00hello_world\x00\x00");
        buf.extend_from_slice(&[0xFF, 0xFE]);
        assert_eq!(buf.len() % 2, 1);
        for &b in b"SecretKey" {
            buf.push(b);
            buf.push(0x00);
        }
        buf.extend_from_slice(&[0x00, 0x00, 0xFF]);
        assert_eq!(buf.len() % 2, 0);
        for &b in b"BigEndStr" {
            buf.push(0x00);
            buf.push(b);
        }
        buf.extend_from_slice(b"\x00\x00");

        let container = ContainerInfo::none();
        let report = extract_strings(&buf, 0, &container, StringEncoding::All, 4, 50, None);
        let values: Vec<(&str, &str)> = report
            .strings
            .iter()
            .map(|s| (s.encoding, s.value.as_str()))
            .collect();
        assert_eq!(
            values,
            vec![
                ("ascii", "hello_world"),
                ("utf16le", "SecretKey"),
                ("utf16be", "BigEndStr"),
            ]
        );
    }

    #[test]
    fn test_adjacent_ascii_nul_then_utf16le_preserves_both_strings() {
        let buf = b"hello\x00W\x00i\x00d\x00e\x00\x00\x00";
        let container = ContainerInfo::none();
        let report = extract_strings(buf, 0, &container, StringEncoding::All, 4, 50, None);
        let values: Vec<(&str, &str)> = report
            .strings
            .iter()
            .map(|s| (s.encoding, s.value.as_str()))
            .collect();
        assert_eq!(values, vec![("ascii", "hello"), ("utf16le", "Wide")]);
    }

    #[test]
    fn test_strings_filter_matches_past_256_chars_and_rejects_tabs() {
        let mut huge = "A".repeat(300);
        huge.push_str("NEEDLE_TAIL");
        let mut buf = huge.into_bytes();
        buf.extend_from_slice(b"\x00\t\t\t\t\x00flag{found_me}\x00");

        let container = ContainerInfo::none();
        let all = extract_strings(&buf, 0x1000, &container, StringEncoding::Ascii, 4, 10, None);
        assert_eq!(all.strings.len(), 2);
        assert_eq!(all.strings[0].value.len(), MAX_STRING_VALUE_CHARS);
        assert!(all.strings[0].value_truncated);
        assert_eq!(all.strings[0].byte_len, 311);
        assert_eq!(all.strings[0].offset, "0x1000");

        let tail_hit = extract_strings(
            &buf,
            0,
            &container,
            StringEncoding::Ascii,
            4,
            10,
            Some("needle_tail"),
        );
        assert_eq!(tail_hit.strings.len(), 1);
        assert!(tail_hit.strings[0].value_truncated);
    }

    #[test]
    fn test_utf16_passes_do_not_starve_each_other() {
        let mut buf = Vec::new();
        for idx in 0..10u8 {
            let label = format!("LeStr{:02}", idx);
            for &b in label.as_bytes() {
                buf.push(b);
                buf.push(0);
            }
            buf.extend_from_slice(&[0xFF, 0xFF]);
        }
        for &b in b"BeTarget" {
            buf.push(0);
            buf.push(b);
        }
        buf.extend_from_slice(&[0, 0]);
        let container = ContainerInfo::none();
        let rep = extract_strings(
            &buf,
            0,
            &container,
            StringEncoding::All,
            4,
            5,
            Some("betarget"),
        );
        assert_eq!(rep.strings.len(), 1);
        assert_eq!(rep.strings[0].encoding, "utf16be");
        assert_eq!(rep.strings[0].value, "BeTarget");
    }
}
