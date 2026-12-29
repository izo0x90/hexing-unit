//! Streaming `ByteSource`-backed function prologue scanner for large binaries and firmware.

use capstone::Capstone;
use hexing_plugin_sdk::ByteSource;

use crate::arch::{ArchKind, SyntaxKind, build_capstone};
use crate::cfg::{
    MAX_PROLOGUE_LIMIT, MAX_PROLOGUE_VERIFY_ATTEMPTS, PROLOGUE_PREVIEW_BYTES, PrologueHit,
    PrologueScanOutput, WORD_BYTES, append_cfg_warn, find_prologues, match_prologue_pattern,
    verify_prologue_preview,
};
use crate::container::DetectedContainer;

const PROLOGUE_STREAM_CHUNK: usize = 64 * 1024;
const MAX_STREAM_PROLOGUE_SCAN_BYTES: u64 = 4 * 1024 * 1024;

struct StreamRange {
    name: String,
    start_abs: u64,
    end_abs: u64,
    base_va: Option<u64>,
}

struct StreamPlan {
    ranges: Vec<StreamRange>,
    truncated: bool,
    warning: Option<String>,
}

struct StreamScanState<'a> {
    cs: &'a Capstone,
    arch: ArchKind,
    limit: usize,
    hits: Vec<PrologueHit>,
    scanned_bytes: usize,
    verify_attempts: usize,
    truncated: bool,
    warning: Option<String>,
}

/// Scans executable regions (or raw firmware) using `ByteSource` streaming when available.
pub fn find_prologues_from_source(
    source: ByteSource<'_>,
    bytes: &[u8],
    slice_offset: u64,
    arch: ArchKind,
    detected: &DetectedContainer,
    base_va_override: Option<u64>,
    max_results: usize,
) -> Result<PrologueScanOutput, String> {
    if !source.is_available() || source.is_explicit_range() {
        return find_prologues(bytes, slice_offset, arch, detected, base_va_override, max_results);
    }
    if slice_offset == 0 && source.total_len() <= bytes.len() as u64 {
        return find_prologues(bytes, 0, arch, detected, base_va_override, max_results);
    }
    let limit = max_results.clamp(1, MAX_PROLOGUE_LIMIT);
    let syntax = SyntaxKind::resolve(arch, None)?;
    let cs = build_capstone(arch, syntax, false)?;

    let mut warning = None;
    let effective_override = match base_va_override {
        Some(va) if arch.is_thumb() && (va & 1) == 1 => {
            append_cfg_warn(
                &mut warning,
                "Thumb base_va had odd LSB bit 0 set; masked to even address",
            );
            Some(va & !1)
        }
        other => other,
    };

    let plan = build_stream_ranges(source.total_len(), slice_offset, detected, effective_override);
    if let Some(w) = plan.warning {
        append_cfg_warn(&mut warning, &w);
    }
    let mut state = StreamScanState {
        cs: &cs,
        arch,
        limit,
        hits: Vec::new(),
        scanned_bytes: 0,
        verify_attempts: 0,
        truncated: plan.truncated,
        warning,
    };
    let mut buf = vec![0u8; PROLOGUE_STREAM_CHUNK + PROLOGUE_PREVIEW_BYTES];
    for range in &plan.ranges {
        if state.hits.len() >= state.limit {
            state.truncated = true;
            break;
        }
        if state.verify_attempts >= MAX_PROLOGUE_VERIFY_ATTEMPTS {
            state.truncated = true;
            append_cfg_warn(
                &mut state.warning,
                "prologue verification budget (4096 candidates) exhausted",
            );
            break;
        }
        stream_single_range(source, range, &mut buf, &mut state);
    }

    Ok(PrologueScanOutput {
        scanned_bytes: state.scanned_bytes,
        truncated: state.truncated,
        warning: state.warning,
        hits: state.hits,
    })
}

fn build_stream_ranges(
    total_len: u64,
    slice_offset: u64,
    detected: &DetectedContainer,
    base_va_override: Option<u64>,
) -> StreamPlan {
    if slice_offset == 0 && base_va_override.is_none() && !detected.code_regions.is_empty() {
        return build_container_stream_ranges(total_len, detected);
    }
    let start = slice_offset.min(total_len);
    let avail = total_len.saturating_sub(start);
    let capped = avail.min(MAX_STREAM_PROLOGUE_SCAN_BYTES);
    let end = start.saturating_add(capped);
    let truncated = avail > MAX_STREAM_PROLOGUE_SCAN_BYTES;
    let resolved_va = base_va_override.or_else(|| detected.map_file_offset_to_va(start));
    StreamPlan {
        ranges: vec![StreamRange {
            name: "raw".to_string(),
            start_abs: start,
            end_abs: end,
            base_va: resolved_va,
        }],
        truncated,
        warning: None,
    }
}

fn build_container_stream_ranges(total_len: u64, detected: &DetectedContainer) -> StreamPlan {
    let mut ranges = Vec::new();
    let mut remaining_budget = MAX_STREAM_PROLOGUE_SCAN_BYTES;
    let mut truncated = false;
    for reg in &detected.code_regions {
        if reg.file_offset >= total_len || reg.size == 0 {
            truncated = true;
            continue;
        }
        if remaining_budget == 0 {
            truncated = true;
            break;
        }
        let max_region_end = reg.file_offset.saturating_add(reg.size).min(total_len);
        let region_len = max_region_end.saturating_sub(reg.file_offset);
        let take = region_len.min(remaining_budget);
        if take < reg.size {
            truncated = true;
        }
        if take > 0 {
            ranges.push(StreamRange {
                name: reg.name.clone(),
                start_abs: reg.file_offset,
                end_abs: reg.file_offset.saturating_add(take),
                base_va: Some(reg.va),
            });
            remaining_budget = remaining_budget.saturating_sub(take);
        }
    }
    let warning = truncated.then(|| {
        "executable region prologue scan reached file end or 4 MiB scan budget".to_string()
    });
    StreamPlan {
        ranges,
        truncated,
        warning,
    }
}

fn stream_single_range(
    source: ByteSource<'_>,
    range: &StreamRange,
    buf: &mut [u8],
    state: &mut StreamScanState<'_>,
) {
    let step = state.arch.insn_align();
    let mut chunk_abs = range.start_abs;
    let mut suppress_frame_abs: Option<u64> = None;

    while chunk_abs < range.end_abs {
        if state.hits.len() >= state.limit || state.verify_attempts >= MAX_PROLOGUE_VERIFY_ATTEMPTS
        {
            state.truncated = true;
            break;
        }
        let remain = range.end_abs.saturating_sub(chunk_abs);
        let scan_len = usize::try_from(remain)
            .unwrap_or(PROLOGUE_STREAM_CHUNK)
            .min(PROLOGUE_STREAM_CHUNK);
        let read_len = usize::try_from(remain)
            .unwrap_or(buf.len())
            .min(scan_len.saturating_add(PROLOGUE_PREVIEW_BYTES));
        let Some(n) = read_prologue_chunk(source, chunk_abs, &mut buf[..read_len], state) else {
            break;
        };
        let eff_scan = scan_len.min(n);
        let scanned = scan_chunk(
            &buf[..n],
            eff_scan,
            chunk_abs,
            range,
            step,
            &mut suppress_frame_abs,
            state,
        );
        state.scanned_bytes = state.scanned_bytes.saturating_add(scanned);
        if n < read_len {
            break;
        }
        chunk_abs = chunk_abs.saturating_add(eff_scan as u64);
    }
}

fn scan_chunk(
    window: &[u8],
    scan_len: usize,
    chunk_abs: u64,
    range: &StreamRange,
    step: usize,
    suppress_frame_abs: &mut Option<u64>,
    state: &mut StreamScanState<'_>,
) -> usize {
    let mut pos = 0usize;
    while pos < scan_len {
        if state.hits.len() >= state.limit {
            state.truncated = true;
            break;
        }
        if state.verify_attempts >= MAX_PROLOGUE_VERIFY_ATTEMPTS {
            state.truncated = true;
            append_cfg_warn(
                &mut state.warning,
                "prologue verification budget (4096 candidates) exhausted",
            );
            break;
        }
        let abs_off = chunk_abs.saturating_add(pos as u64);
        if let Some((pat, is_landing_pad)) = match_prologue_pattern(state.arch, &window[pos..]) {
            if !is_landing_pad && *suppress_frame_abs == Some(abs_off) {
                pos = pos.saturating_add(step);
                continue;
            }
            state.verify_attempts += 1;
            let va = range
                .base_va
                .map(|b| b.saturating_add(abs_off.saturating_sub(range.start_abs)))
                .unwrap_or(abs_off);
            let preview_end = pos.saturating_add(PROLOGUE_PREVIEW_BYTES).min(window.len());
            if let Some(preview) =
                verify_prologue_preview(state.cs, &window[pos..preview_end], va)
            {
                state.hits.push(PrologueHit {
                    file_offset: format!("0x{:x}", abs_off),
                    va: format!("0x{:x}", va),
                    region: range.name.clone(),
                    pattern: pat,
                    preview,
                });
                if is_landing_pad {
                    *suppress_frame_abs = Some(abs_off.saturating_add(WORD_BYTES as u64));
                }
            }
        }
        pos = pos.saturating_add(step);
    }
    pos.min(scan_len)
}

fn read_prologue_chunk(
    source: ByteSource<'_>,
    chunk_abs: u64,
    dst: &mut [u8],
    state: &mut StreamScanState<'_>,
) -> Option<usize> {
    match read_up_to(source, chunk_abs, dst) {
        Ok(n) if n > 0 => {
            if n < dst.len() {
                state.truncated = true;
                append_cfg_warn(
                    &mut state.warning,
                    "byte source reached EOF before executable region end",
                );
            }
            Some(n)
        }
        Ok(_) => {
            state.truncated = true;
            append_cfg_warn(
                &mut state.warning,
                "byte source reached EOF before executable region end",
            );
            None
        }
        Err(_) => {
            state.truncated = true;
            append_cfg_warn(
                &mut state.warning,
                "byte source read stopped early during prologue scan",
            );
            None
        }
    }
}

fn read_up_to(source: ByteSource<'_>, mut offset: u64, dst: &mut [u8]) -> Result<usize, ()> {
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
