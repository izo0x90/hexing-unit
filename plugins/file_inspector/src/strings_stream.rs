//! Single-pass bounded streaming string extractor over C-ABI v3 [`ByteSource`].
//!
//! Preserves exact cross-chunk ASCII and UTF-16LE/UTF-16BE run boundaries, shadow
//! suppression, arbitrary-length streaming `filter` matching, and section/VA annotation
//! in a single pass with bounded RAM and zero double-reads.

use std::collections::VecDeque;

use hexing_plugin_sdk::ByteSource;

use crate::container::ContainerInfo;
use crate::strings::{
    MAX_MIN_STRING_LEN, MAX_STRING_VALUE_CHARS, MAX_STRINGS_LIMIT, MIN_STRING_LEN_FLOOR,
    RawCandidate, StringEncoding, StringsReport, build_section_spans, decode_utf16_ascii_unit,
    extract_strings_with_container_base, is_printable_ascii, materialize_entries_abs,
    resolve_utf16_shadows,
};

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub(crate) const STREAM_CAP_DEFAULT: u64 = 16 * 1024 * 1024;
const UTF16_UNIT_BYTES: usize = 2;
const MAX_UTF16_LANES: usize = 4;

/// Streaming case-insensitive ASCII substring matcher using O(filter.len()) memory.
struct FilterMatcher {
    matched: bool,
    ring: Vec<u8>,
}

impl FilterMatcher {
    fn new(needle: Option<&[u8]>) -> Self {
        Self {
            matched: needle.is_none_or(<[u8]>::is_empty),
            ring: Vec::new(),
        }
    }

    fn reset(&mut self, needle: Option<&[u8]>) {
        self.matched = needle.is_none_or(<[u8]>::is_empty);
        self.ring.clear();
    }

    fn push_byte(&mut self, b: u8, needle: Option<&[u8]>) {
        if self.matched {
            return;
        }
        let Some(pat) = needle else {
            self.matched = true;
            return;
        };
        if pat.is_empty() {
            self.matched = true;
            return;
        }
        let low = b.to_ascii_lowercase();
        if self.ring.len() == pat.len() {
            self.ring.remove(0);
        }
        self.ring.push(low);
        if self.ring.len() == pat.len() && self.ring.as_slice() == pat {
            self.matched = true;
        }
    }
}

/// Extracts strings using C-ABI v3 [`ByteSource`] streaming when available and not restricted
/// to an explicit `--length` range; otherwise scans `fallback_bytes` directly.
#[allow(clippy::too_many_arguments)]
pub fn extract_strings_from_source(
    source: ByteSource<'_>,
    fallback_bytes: &[u8],
    base_offset: u64,
    container: &ContainerInfo,
    container_base_offset: u64,
    encoding: StringEncoding,
    min_len: usize,
    max_strings: usize,
    filter: Option<&str>,
) -> StringsReport {
    extract_strings_from_source_capped(
        source,
        fallback_bytes,
        base_offset,
        container,
        container_base_offset,
        encoding,
        min_len,
        max_strings,
        filter,
        STREAM_CAP_DEFAULT,
    )
}

/// Like [`extract_strings_from_source`], with an explicit streaming scan-byte ceiling
/// (used by `inspect` so container + entropy + strings stay well inside `TOOL_MAX_TOTAL_BYTES`).
#[allow(clippy::too_many_arguments)]
pub fn extract_strings_from_source_capped(
    source: ByteSource<'_>,
    fallback_bytes: &[u8],
    base_offset: u64,
    container: &ContainerInfo,
    container_base_offset: u64,
    encoding: StringEncoding,
    min_len: usize,
    max_strings: usize,
    filter: Option<&str>,
    scan_cap_bytes: u64,
) -> StringsReport {
    let file_size = if source.is_available() {
        source.total_len()
    } else {
        fallback_bytes.len() as u64
    };
    if !source.is_available() || source.is_explicit_range() {
        return extract_strings_with_container_base(
            fallback_bytes,
            base_offset,
            file_size,
            container,
            container_base_offset,
            encoding,
            min_len,
            max_strings,
            filter,
        );
    }

    let min_chars = min_len.clamp(MIN_STRING_LEN_FLOOR, MAX_MIN_STRING_LEN);
    let max_out = max_strings.clamp(1, MAX_STRINGS_LIMIT);
    let filter_bytes: Option<Vec<u8>> = filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase().into_bytes());

    let (mut candidates, bytes_scanned, mut truncated) = run_single_pass_stream(
        source,
        base_offset,
        file_size,
        encoding,
        min_chars,
        max_out,
        filter_bytes.as_deref(),
        scan_cap_bytes.min(STREAM_CAP_DEFAULT),
    );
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
        slice_bytes: usize::try_from(bytes_scanned).unwrap_or(usize::MAX),
        file_size,
        encoding: encoding.as_str(),
        min_len: min_chars,
        count: entries.len(),
        truncated,
        strings: entries,
    }
}

struct AsciiRun {
    start: u64,
    total_len: usize,
    preview: Vec<u8>,
    matcher: FilterMatcher,
}

impl AsciiRun {
    fn new(start: u64, filter: Option<&[u8]>) -> Self {
        Self {
            start,
            total_len: 0,
            preview: Vec::new(),
            matcher: FilterMatcher::new(filter),
        }
    }

    fn push_byte(&mut self, b: u8, filter: Option<&[u8]>) {
        self.total_len = self.total_len.saturating_add(1);
        if self.preview.len() < MAX_STRING_VALUE_CHARS {
            self.preview.push(b);
        }
        self.matcher.push_byte(b, filter);
    }
}

struct Utf16Lane {
    enc_name: &'static str,
    little_endian: bool,
    parity: u64,
    active_start: u64,
    active_chars: usize,
    preview: Vec<u8>,
    matcher: FilterMatcher,
    pass_added: usize,
    exhausted: bool,
}

impl Utf16Lane {
    fn new(enc_name: &'static str, little_endian: bool, parity: u64, filter: Option<&[u8]>) -> Self {
        Self {
            enc_name,
            little_endian,
            parity,
            active_start: 0,
            active_chars: 0,
            preview: Vec::new(),
            matcher: FilterMatcher::new(filter),
            pass_added: 0,
            exhausted: false,
        }
    }

    fn flush(
        &mut self,
        end_abs: u64,
        min_chars: usize,
        per_pass_cap: usize,
        filter: Option<&[u8]>,
        out: &mut Vec<RawCandidate>,
        truncated: &mut bool,
    ) {
        let chars = self.active_chars;
        let matched = self.matcher.matched;
        self.active_chars = 0;
        self.matcher.reset(filter);
        if chars < min_chars || !matched {
            self.preview.clear();
            return;
        }
        if self.pass_added >= per_pass_cap {
            *truncated = true;
            self.exhausted = true;
            self.preview.clear();
            return;
        }
        let value = self.preview.iter().map(|&b| b as char).collect();
        self.preview.clear();
        out.push(RawCandidate {
            abs_start: self.active_start,
            abs_end: end_abs,
            char_count: chars,
            encoding: self.enc_name,
            value,
            value_truncated: chars > MAX_STRING_VALUE_CHARS,
        });
        self.pass_added = self.pass_added.saturating_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    fn feed_pair(
        &mut self,
        abs: u64,
        b0: u8,
        b1: u8,
        min_chars: usize,
        per_pass_cap: usize,
        filter: Option<&[u8]>,
        overlaps_ascii: bool,
        out: &mut Vec<RawCandidate>,
        truncated: &mut bool,
    ) {
        if self.exhausted {
            return;
        }
        if overlaps_ascii {
            if self.active_chars > 0 {
                self.flush(abs, min_chars, per_pass_cap, filter, out, truncated);
            }
            return;
        }
        if let Some(ch) = decode_utf16_ascii_unit(b0, b1, self.little_endian) {
            if self.active_chars == 0 {
                self.active_start = abs;
                self.preview.clear();
                self.matcher.reset(filter);
            }
            self.active_chars = self.active_chars.saturating_add(1);
            if self.preview.len() < MAX_STRING_VALUE_CHARS {
                self.preview.push(ch as u8);
            }
            self.matcher.push_byte(ch as u8, filter);
        } else if self.active_chars > 0 {
            self.flush(abs, min_chars, per_pass_cap, filter, out, truncated);
        }
    }
}

fn build_utf16_lanes(encoding: StringEncoding, filter: Option<&[u8]>) -> Vec<Utf16Lane> {
    let mut lanes = Vec::with_capacity(MAX_UTF16_LANES);
    if matches!(encoding, StringEncoding::All | StringEncoding::Utf16Le) {
        lanes.push(Utf16Lane::new("utf16le", true, 0, filter));
        lanes.push(Utf16Lane::new("utf16le", true, 1, filter));
    }
    if matches!(encoding, StringEncoding::All | StringEncoding::Utf16Be) {
        lanes.push(Utf16Lane::new("utf16be", false, 0, filter));
        lanes.push(Utf16Lane::new("utf16be", false, 1, filter));
    }
    lanes
}

fn read_up_to_strings(source: ByteSource<'_>, mut offset: u64, dst: &mut [u8]) -> Result<usize, ()> {
    let mut filled = 0usize;
    while filled < dst.len() {
        match source.read_at(offset, &mut dst[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled = filled.saturating_add(n);
                offset = offset.saturating_add(n as u64);
            }
            Err(_) => return if filled > 0 { Ok(filled) } else { Err(()) },
        }
    }
    Ok(filled)
}

fn pair_overlaps_window(abs: u64, ranges: &VecDeque<(u64, u64)>) -> bool {
    let pair_end = abs.saturating_add(UTF16_UNIT_BYTES as u64);
    for &(r_start, r_end) in ranges {
        if r_start >= pair_end {
            break;
        }
        if abs < r_end && pair_end > r_start {
            return true;
        }
    }
    false
}

struct SinglePassState<'a> {
    want_ascii: bool,
    want_utf16: bool,
    min_chars: usize,
    max_out: usize,
    filter: Option<&'a [u8]>,
    ascii_active: Option<AsciiRun>,
    ascii_candidates: Vec<RawCandidate>,
    ascii_exhausted: bool,
    ascii_cutoff: Option<u64>,
    ascii_window: VecDeque<(u64, u64)>,
    utf16_lanes: Vec<Utf16Lane>,
    utf16_pool: Vec<RawCandidate>,
    utf16_tail_start: u64,
    utf16_tail: Vec<u8>,
    truncated: bool,
}

impl<'a> SinglePassState<'a> {
    fn new(
        encoding: StringEncoding,
        base_offset: u64,
        min_chars: usize,
        max_out: usize,
        filter: Option<&'a [u8]>,
        truncated: bool,
    ) -> Self {
        let want_ascii = matches!(encoding, StringEncoding::All | StringEncoding::Ascii);
        let want_utf16 = !matches!(encoding, StringEncoding::Ascii);
        Self {
            want_ascii,
            want_utf16,
            min_chars,
            max_out,
            filter,
            ascii_active: None,
            ascii_candidates: Vec::new(),
            ascii_exhausted: !want_ascii,
            ascii_cutoff: None,
            ascii_window: VecDeque::new(),
            utf16_lanes: if want_utf16 {
                build_utf16_lanes(encoding, filter)
            } else {
                Vec::new()
            },
            utf16_pool: Vec::new(),
            utf16_tail_start: base_offset,
            utf16_tail: Vec::new(),
            truncated,
        }
    }

    fn all_done(&self) -> bool {
        let utf16_done = self.utf16_lanes.iter().all(|l| l.exhausted);
        self.ascii_exhausted && utf16_done
    }

    fn finish_ascii_run(&mut self, run: AsciiRun, end: u64) {
        if run.total_len < self.min_chars {
            return;
        }
        if self.want_utf16 {
            self.ascii_window.push_back((run.start, end));
        }
        if !run.matcher.matched || self.ascii_exhausted {
            return;
        }
        if self.ascii_candidates.len() >= self.max_out {
            self.truncated = true;
            self.ascii_exhausted = true;
            if self.ascii_cutoff.is_none() {
                self.ascii_cutoff = Some(run.start);
            }
            return;
        }
        let value = run.preview.iter().map(|&b| b as char).collect();
        self.ascii_candidates.push(RawCandidate {
            abs_start: run.start,
            abs_end: end,
            char_count: run.total_len,
            encoding: "ascii",
            value,
            value_truncated: run.total_len > MAX_STRING_VALUE_CHARS,
        });
    }

    fn scan_ascii_chunk(&mut self, chunk_start: u64, data: &[u8]) {
        if !self.want_ascii {
            return;
        }
        for (i, &b) in data.iter().enumerate() {
            let abs = chunk_start.saturating_add(i as u64);
            if is_printable_ascii(b) {
                let run = self
                    .ascii_active
                    .get_or_insert_with(|| AsciiRun::new(abs, self.filter));
                run.push_byte(b, self.filter);
            } else if let Some(run) = self.ascii_active.take() {
                self.finish_ascii_run(run, abs);
            }
        }
    }

    fn drain_utf16_bytes(&mut self, safe_end: u64, force_eof: bool) {
        if !self.want_utf16 || self.utf16_tail.is_empty() {
            return;
        }
        let eff_end = match self.ascii_cutoff {
            Some(cut) => safe_end.min(cut),
            None => safe_end,
        };
        let tail_start = self.utf16_tail_start;
        let avail_u64 = eff_end.saturating_sub(tail_start);
        let avail = usize::try_from(avail_u64)
            .unwrap_or(self.utf16_tail.len())
            .min(self.utf16_tail.len());
        if avail < UTF16_UNIT_BYTES {
            if force_eof {
                self.flush_all_utf16(eff_end);
                self.utf16_tail.clear();
            }
            return;
        }
        let pair_limit = avail.saturating_sub(1);
        for rel in 0..pair_limit {
            let abs = tail_start.saturating_add(rel as u64);
            let b0 = self.utf16_tail[rel];
            let b1 = self.utf16_tail[rel + 1];
            let overlaps = pair_overlaps_window(abs, &self.ascii_window);
            let parity = abs & 1;
            for lane in &mut self.utf16_lanes {
                if lane.parity == parity {
                    lane.feed_pair(
                        abs,
                        b0,
                        b1,
                        self.min_chars,
                        self.max_out,
                        self.filter,
                        overlaps,
                        &mut self.utf16_pool,
                        &mut self.truncated,
                    );
                }
            }
        }
        if force_eof {
            self.flush_all_utf16(eff_end);
            self.utf16_tail.clear();
        } else {
            self.utf16_tail.drain(..pair_limit);
            self.utf16_tail_start = tail_start.saturating_add(pair_limit as u64);
        }
        while let Some(&(_, r_end)) = self.ascii_window.front() {
            if r_end <= self.utf16_tail_start {
                self.ascii_window.pop_front();
            } else {
                break;
            }
        }
    }

    fn process_chunk(&mut self, pos: u64, data: &[u8]) -> u64 {
        let chunk_end = pos.saturating_add(data.len() as u64);
        self.scan_ascii_chunk(pos, data);
        if self.want_utf16 {
            self.utf16_tail.extend_from_slice(data);
            let safe_end = match &self.ascii_active {
                Some(run) if run.total_len < self.min_chars => run.start,
                Some(run) => {
                    self.ascii_window.push_back((run.start, chunk_end));
                    chunk_end
                }
                None => chunk_end,
            };
            self.drain_utf16_bytes(safe_end, false);
            if let Some(run) = &self.ascii_active
                && run.total_len >= self.min_chars
            {
                self.ascii_window.pop_back();
            }
        }
        chunk_end
    }

    fn flush_all_utf16(&mut self, end_abs: u64) {
        for lane in &mut self.utf16_lanes {
            if lane.active_chars > 0 {
                lane.flush(
                    end_abs,
                    self.min_chars,
                    self.max_out,
                    self.filter,
                    &mut self.utf16_pool,
                    &mut self.truncated,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single_pass_stream(
    source: ByteSource<'_>,
    base_offset: u64,
    file_size: u64,
    encoding: StringEncoding,
    min_chars: usize,
    max_out: usize,
    filter_bytes: Option<&[u8]>,
    scan_cap: u64,
) -> (Vec<RawCandidate>, u64, bool) {
    let avail = file_size.saturating_sub(base_offset);
    let scan_len = avail.min(scan_cap);
    let scan_end = base_offset.saturating_add(scan_len);
    let mut state = SinglePassState::new(
        encoding,
        base_offset,
        min_chars,
        max_out,
        filter_bytes,
        avail > scan_len,
    );
    let mut chunk = vec![0u8; STREAM_CHUNK_BYTES];
    let mut pos = base_offset;

    while pos < scan_end && !state.all_done() {
        let want = usize::try_from(scan_end.saturating_sub(pos))
            .unwrap_or(STREAM_CHUNK_BYTES)
            .min(STREAM_CHUNK_BYTES);
        let n = match read_up_to_strings(source, pos, &mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                state.truncated = true;
                break;
            }
        };
        pos = state.process_chunk(pos, &chunk[..n]);
        if let Some(cut) = state.ascii_cutoff
            && pos >= cut
        {
            break;
        }
    }

    if let Some(run) = state.ascii_active.take() {
        state.finish_ascii_run(run, pos);
    }
    state.drain_utf16_bytes(pos, true);
    if state.want_utf16 {
        resolve_utf16_shadows(state.utf16_pool, &mut state.ascii_candidates);
    }
    (
        state.ascii_candidates,
        pos.saturating_sub(base_offset),
        state.truncated,
    )
}
