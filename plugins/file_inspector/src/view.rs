//! 3-pane TUI / MCP viewport renderer (`Category | Location | Detail`) with full-slice
//! content-hash caching, O(1) cursor-driven TUI row scrolling, and Pure-TOON agent representation.

use hexing_plugin_sdk::{ByteSource, TransformContext};
use hexing_plugin_sdk::abi::FFIPaneMetadata;
use hexing_plugin_sdk::text::{encode_toon_scalar, sanitize_single_line_text};

use crate::container::{ContainerInfo, ContainerKind, ParseOptions};
use crate::container_source::parse_container_from_source;
use crate::entropy::{DEFAULT_ANOMALY_THRESHOLD, DEFAULT_ENTROPY_WINDOW, analyze_entropy};
use crate::magic::detect_magic;
use crate::strings::StringEncoding;

pub const VIEW_COLS: usize = 1024;
const PANE_WIDTH_CATEGORY: u64 = 12;
const PANE_WIDTH_LOCATION: u64 = 18;
const PANE_WIDTH_DETAIL_WEIGHT: u64 = 1;

const VIEW_ENTROPY_MAX_WINDOWS: usize = 32;
const VIEW_MAX_ANOMALIES: usize = 8;
const VIEW_MAX_CRYPTO: usize = 12;
const VIEW_MAX_SECTIONS: usize = 24;
const VIEW_MAX_SEGMENTS: usize = 16;
const VIEW_MAX_STRINGS: usize = 16;
const VIEW_MIN_STRING_LEN: usize = 6;
const VIEW_MAX_ARCHIVE_MEMBERS: usize = 12;

const HASH_WORD_BYTES: usize = 8;
const HASH_ROTATE_BITS: u32 = 5;
const FXHASH_K: u64 = 0x517c_c1b7_2722_0a95;
const SOURCE_HEAD_HASH_LEN: usize = 64;

pub static FILE_INSPECTOR_PANES: &[FFIPaneMetadata] = &[
    FFIPaneMetadata::fixed("category", "Category", PANE_WIDTH_CATEGORY, true),
    FFIPaneMetadata::fixed("location", "Location", PANE_WIDTH_LOCATION, true),
    FFIPaneMetadata::proportional("detail", "Detail", PANE_WIDTH_DETAIL_WEIGHT, false),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    start_offset: u64,
    len: usize,
    content_hash: u64,
    source_available: bool,
    source_total_len: u64,
    source_head_hash: u64,
}

#[derive(Debug, Clone)]
pub struct TriageRow {
    pub category: String,
    pub location: String,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct InspectorViewportState {
    cache_key: Option<CacheKey>,
    all_rows: Vec<TriageRow>,
    row_scroll: usize,
    agent_rep: String,
}

impl InspectorViewportState {
    pub fn transform(&mut self, ctx: TransformContext<'_>) {
        let source_head_hash = compute_source_head_hash(ctx.source);
        let file_size = if ctx.source.is_available() {
            ctx.source.total_len()
        } else {
            ctx.bytes.len() as u64
        };
        let key = CacheKey {
            start_offset: ctx.start_offset,
            len: ctx.bytes.len(),
            content_hash: full_slice_hash(ctx.bytes),
            source_available: ctx.source.is_available(),
            source_total_len: ctx.source.total_len(),
            source_head_hash,
        };
        if self.cache_key != Some(key) {
            let rows = if ctx.start_offset == 0 {
                build_full_triage_rows(ctx.bytes, ctx.source, file_size)
            } else {
                build_window_triage_rows(ctx.bytes, ctx.start_offset, ctx.source)
            };
            self.agent_rep = format_agent_toon(&rows, ctx.start_offset, ctx.bytes.len(), file_size);
            self.all_rows = rows;
            self.cache_key = Some(key);
        }
        self.row_scroll = compute_row_scroll(
            ctx.start_offset,
            ctx.cursor_offset,
            ctx.cols,
            self.all_rows.len(),
        );
    }

    pub fn line_count(&self) -> usize {
        self.all_rows.len().saturating_sub(self.row_scroll)
    }

    pub fn get_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        let row = self.all_rows.get(self.row_scroll.saturating_add(line_idx))?;
        match pane_idx {
            0 => Some(row.category.as_str()),
            1 => Some(row.location.as_str()),
            2 => Some(row.detail.as_str()),
            _ => None,
        }
    }

    pub fn get_agent_representation(&self) -> &str {
        &self.agent_rep
    }
}

fn compute_row_scroll(
    start_offset: u64,
    cursor_offset: u64,
    cols: usize,
    total_rows: usize,
) -> usize {
    if start_offset != 0 || total_rows == 0 {
        return 0;
    }
    let step = cols.max(1) as u64;
    let raw = usize::try_from(cursor_offset / step).unwrap_or(usize::MAX);
    raw.min(total_rows.saturating_sub(1))
}

/// Fast 8-byte chunked non-cryptographic hash over 100% of `bytes` so mid-buffer edits
/// never hit a stale viewport cache.
fn full_slice_hash(bytes: &[u8]) -> u64 {
    let mut hash = bytes.len() as u64;
    let (chunks, remainder) = bytes.as_chunks::<HASH_WORD_BYTES>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        hash = (hash.rotate_left(HASH_ROTATE_BITS) ^ word).wrapping_mul(FXHASH_K);
    }
    for &b in remainder {
        hash = (hash.rotate_left(HASH_ROTATE_BITS) ^ u64::from(b)).wrapping_mul(FXHASH_K);
    }
    hash
}

fn push_row(rows: &mut Vec<TriageRow>, cat: &str, loc: String, detail: String) {
    rows.push(TriageRow {
        category: sanitize_single_line_text(cat),
        location: sanitize_single_line_text(&loc),
        detail: sanitize_single_line_text(&detail),
    });
}

fn compute_source_head_hash(source: ByteSource<'_>) -> u64 {
    if !source.is_available() {
        return 0;
    }
    let mut buf = [0u8; SOURCE_HEAD_HASH_LEN];
    let n = source.read_at(0, &mut buf).unwrap_or(0);
    full_slice_hash(&buf[..n])
}

fn build_full_triage_rows(bytes: &[u8], source: ByteSource<'_>, file_size: u64) -> Vec<TriageRow> {
    let mut rows = Vec::new();
    let magic = detect_magic(bytes);
    push_row(
        &mut rows,
        "Format",
        format!("0x0+{}B", file_size),
        format!("{} ({})", magic.format, magic.mime),
    );

    let container = parse_container_from_source(source, bytes, 0, ParseOptions::VIEWPORT);
    append_container_rows(&mut rows, &container);
    append_entropy_and_crypto_rows(&mut rows, bytes, 0);
    append_section_and_segment_rows(&mut rows, &container);
    append_string_rows(&mut rows, bytes, 0, &container, 0);
    rows
}

fn build_window_triage_rows(
    bytes: &[u8],
    start_offset: u64,
    source: ByteSource<'_>,
) -> Vec<TriageRow> {
    let mut rows = Vec::new();
    let magic = detect_magic(bytes);
    push_row(
        &mut rows,
        "Window",
        format!("0x{:x}+{}B", start_offset, bytes.len()),
        format!("Carved sniff: {} ({})", magic.format, magic.mime),
    );
    let (container, container_base) = if source.is_available() {
        (parse_container_from_source(source, &[], start_offset, ParseOptions::LAYOUT_ONLY), 0)
    } else {
        (ContainerInfo::none(), start_offset)
    };
    append_entropy_and_crypto_rows(&mut rows, bytes, start_offset);
    append_string_rows(&mut rows, bytes, start_offset, &container, container_base);
    rows
}

fn append_container_rows(rows: &mut Vec<TriageRow>, c: &ContainerInfo) {
    if c.kind == ContainerKind::None {
        return;
    }
    push_row(
        rows,
        "Container",
        c.kind.as_str().to_ascii_uppercase(),
        format_container_headline(c),
    );
    if let Some(entry) = &c.entry_point {
        let base_note = c
            .image_base
            .map(|b| format!(" | ImageBase 0x{:x}", b))
            .unwrap_or_default();
        push_row(rows, "Entry", entry.clone(), format!("Entry point{}", base_note));
    }
    let hardening = format_hardening_summary(c);
    if !hardening.is_empty() {
        push_row(rows, "Hardening", "mitigations".to_string(), hardening);
    }
    if let Some(interp) = &c.interpreter {
        push_row(rows, "Interp", "loader".to_string(), interp.clone());
    }
    if !c.imports.is_empty() || !c.exports.is_empty() {
        push_row(
            rows,
            "Symbols",
            format!("{} imp / {} exp", c.imports.len(), c.exports.len()),
            format!(
                "sections={} segments={} (call `sections` for full symbol list)",
                c.sections.len(),
                c.segments.len()
            ),
        );
    }
    if let Some(warn) = &c.parse_warning {
        push_row(rows, "Notice", "truncated".to_string(), warn.clone());
    }
    for member in c.archive_members.iter().take(VIEW_MAX_ARCHIVE_MEMBERS) {
        push_row(rows, "Member", "ar".to_string(), member.clone());
    }
}

fn format_container_headline(c: &ContainerInfo) -> String {
    let ftype = c.file_type.as_deref().unwrap_or(c.kind.as_str());
    let mut head = Vec::new();
    if let Some(arch) = c.arch.as_deref() {
        head.push(arch.to_string());
    }
    if let Some(bits) = c.bits {
        head.push(format!("{}-bit", bits));
    }
    if let Some(endian) = c.endian {
        head.push(format!("({})", endian));
    }
    if head.is_empty() {
        ftype.to_string()
    } else {
        format!("{} — {}", head.join(" "), ftype)
    }
}

fn format_hardening_summary(c: &ContainerInfo) -> String {
    let mut parts = Vec::new();
    if let Some(pie) = c.is_pie {
        parts.push(if pie { "PIE:on" } else { "PIE:off" }.to_string());
    }
    if let Some(nx) = c.nx {
        parts.push(if nx { "NX:on" } else { "NX:off" }.to_string());
    }
    if let Some(relro) = c.relro {
        parts.push(format!("RELRO:{}", relro));
    }
    if let Some(aslr) = c.aslr {
        parts.push(if aslr { "ASLR:on" } else { "ASLR:off" }.to_string());
    }
    if let Some(stripped) = c.is_stripped {
        parts.push(if stripped { "stripped" } else { "symbols" }.to_string());
    }
    parts.join(" | ")
}

fn append_entropy_and_crypto_rows(rows: &mut Vec<TriageRow>, bytes: &[u8], base_offset: u64) {
    let rep = analyze_entropy(
        bytes,
        base_offset,
        DEFAULT_ENTROPY_WINDOW,
        VIEW_ENTROPY_MAX_WINDOWS,
        DEFAULT_ANOMALY_THRESHOLD,
    );
    push_row(
        rows,
        "Entropy",
        format!("{:.4} / 8.0", rep.overall_entropy),
        format!(
            "{} | {}/{} high-entropy blocks (>= {:.1})",
            rep.classification,
            rep.high_entropy_blocks,
            rep.total_blocks_scanned,
            DEFAULT_ANOMALY_THRESHOLD
        ),
    );
    for anom in rep.anomalies.iter().take(VIEW_MAX_ANOMALIES) {
        push_row(
            rows,
            "Anomaly",
            anom.start.clone(),
            format!("{}..{} ({}B) peak {:.4}", anom.start, anom.end, anom.len, anom.max_entropy),
        );
    }
    for hit in rep.crypto_constants.iter().take(VIEW_MAX_CRYPTO) {
        push_row(
            rows,
            "Crypto",
            hit.offset.clone(),
            format!("{} ({}, {}B)", hit.name, hit.kind, hit.matched_len),
        );
    }
}

fn append_section_and_segment_rows(rows: &mut Vec<TriageRow>, c: &ContainerInfo) {
    for sec in c.sections.iter().take(VIEW_MAX_SECTIONS) {
        let ent = sec
            .entropy
            .map(|h| format!("H={:.2}", h))
            .unwrap_or_else(|| "H=n/a".to_string());
        push_row(
            rows,
            "Section",
            sec.file_offset.clone(),
            format!(
                "{} | va={} | {}B | {} | {}",
                sec.name, sec.va, sec.file_size, sec.perms, ent
            ),
        );
    }
    if c.sections.len() > VIEW_MAX_SECTIONS {
        push_row(
            rows,
            "Section",
            "...".to_string(),
            format!("+{} more sections (call `sections` tool)", c.sections.len() - VIEW_MAX_SECTIONS),
        );
    }
    for seg in c.segments.iter().take(VIEW_MAX_SEGMENTS) {
        push_row(
            rows,
            "Segment",
            seg.file_offset.clone(),
            format!(
                "{} | va={} | file={}B mem={}B | {}",
                seg.kind, seg.va, seg.file_size, seg.vsize, seg.perms
            ),
        );
    }
}

fn append_string_rows(
    rows: &mut Vec<TriageRow>,
    bytes: &[u8],
    base_offset: u64,
    container: &ContainerInfo,
    container_base_offset: u64,
) {
    let report = crate::strings::extract_strings_with_container_base(
        bytes,
        base_offset,
        bytes.len() as u64,
        container,
        container_base_offset,
        StringEncoding::All,
        VIEW_MIN_STRING_LEN,
        VIEW_MAX_STRINGS,
        None,
    );
    for entry in report.strings {
        let sec_tag = entry
            .section
            .as_deref()
            .map(|s| format!("[{}] ", s))
            .unwrap_or_default();
        push_row(
            rows,
            "String",
            entry.offset,
            format!("{}({}) {}", sec_tag, entry.encoding, entry.value),
        );
    }
}

fn format_agent_toon(
    rows: &[TriageRow],
    start_offset: u64,
    byte_len: usize,
    file_size: u64,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "slice_offset: 0x{:x}\nslice_bytes: {}\nfile_size: {}\nrows[{}\t]{{category\tlocation\tdetail}}:\n",
        start_offset,
        byte_len,
        file_size,
        rows.len()
    ));
    for row in rows {
        out.push_str("  ");
        out.push_str(&encode_toon_scalar(&row.category));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.location));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.detail));
        out.push('\n');
    }
    out
}
