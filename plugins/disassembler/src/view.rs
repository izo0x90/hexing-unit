//! 4-pane TUI / MCP disassembler viewport (`Address | Bytes | Mnemonic | Operands`) with
//! content-hash caching, truthful disassembly from `ctx.start_offset`, exact cursor-row tracking
//! via `partition_point`, and tab-delimited Pure-TOON agent representation.

use hexing_plugin_sdk::abi::FFIPaneMetadata;
use hexing_plugin_sdk::text::{encode_toon_scalar, sanitize_single_line_text};
use hexing_plugin_sdk::{ByteSource, TransformContext};

use crate::arch::SyntaxKind;
use crate::container::DetectedContainer;
use crate::container_source::detect_container_from_source;
use crate::decode::{DecodedInsn, disassemble_slice};

pub const VIEW_COLS: usize = 8;
const MAX_VIEW_INSNS: usize = 256;
// At `start_offset > 0`, neither container heuristic scanning (4096 B) nor `MAX_VIEW_INSNS`
// (<= 256 * 15 = 3840 B) inspects bytes past 4096 B.
const VIEW_NONZERO_HASH_BYTES: usize = 4096;
const SOURCE_HEAD_HASH_LEN: usize = 64;

const PANE_WIDTH_ADDRESS: u64 = 16;
const PANE_WIDTH_BYTES_WEIGHT: u64 = 1;
const PANE_WIDTH_MNEMONIC: u64 = 8;
const PANE_WIDTH_OPERANDS_WEIGHT: u64 = 3;

const HASH_WORD_BYTES: usize = 8;
const HASH_ROTATE_BITS: u32 = 5;
const FXHASH_K: u64 = 0x517c_c1b7_2722_0a95;
const VIEW_SCROLL_LEAD_ROWS: usize = 4;
const VIEW_MIN_ROWS_BEFORE_SCROLL: usize = 20;
const TOON_ROW_ESTIMATE_BYTES: usize = 64;
const TOON_HEADER_ESTIMATE_BYTES: usize = 200;

pub static DISASSEMBLER_PANES: &[FFIPaneMetadata] = &[
    FFIPaneMetadata::fixed("address", "Address", PANE_WIDTH_ADDRESS, true),
    FFIPaneMetadata::proportional("bytes", "Bytes", PANE_WIDTH_BYTES_WEIGHT, true),
    FFIPaneMetadata::fixed("mnemonic", "Mnemonic", PANE_WIDTH_MNEMONIC, true),
    FFIPaneMetadata::proportional("operands", "Operands", PANE_WIDTH_OPERANDS_WEIGHT, false),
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
struct DisasmRow {
    start_off: u64,
    end_off: u64,
    is_insn: bool,
    addr_plain: String,
    addr_cursor: String,
    bytes: String,
    mnemonic: String,
    operands: String,
}

#[derive(Debug, Clone, Default)]
struct CachedMeta {
    arch: String,
    arch_source: &'static str,
    start_offset: u64,
    byte_len: usize,
    truncated: bool,
    warning: Option<String>,
}

#[derive(Debug, Default)]
pub struct DisasmViewportState {
    cache_key: Option<CacheKey>,
    last_cursor: Option<u64>,
    meta: CachedMeta,
    rows: Vec<DisasmRow>,
    active_row: Option<usize>,
    row_scroll: usize,
    agent_rep: String,
}

impl DisasmViewportState {
    pub fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        let hash_window = if ctx.start_offset == 0 {
            ctx.bytes
        } else {
            &ctx.bytes[..ctx.bytes.len().min(VIEW_NONZERO_HASH_BYTES)]
        };
        let key = CacheKey {
            start_offset: ctx.start_offset,
            len: ctx.bytes.len(),
            content_hash: slice_hash(hash_window),
            source_available: ctx.source.is_available(),
            source_total_len: ctx.source.total_len(),
            source_head_hash: compute_source_head_hash(ctx.source),
        };
        let mut rebuilt = false;
        if self.cache_key != Some(key) {
            let detected = detect_container_from_source(ctx.source, ctx.bytes, ctx.start_offset);
            let syntax = SyntaxKind::resolve(detected.arch, None)?;
            let base_va = detected
                .map_file_offset_to_va(ctx.start_offset)
                .unwrap_or(ctx.start_offset);
            let dis = disassemble_slice(
                ctx.bytes,
                ctx.start_offset,
                base_va,
                detected.arch,
                syntax,
                MAX_VIEW_INSNS,
                true,
            )?;
            let rows = build_view_rows(&detected, &dis.instructions, ctx.start_offset, dis.truncated);
            self.meta = CachedMeta {
                arch: detected.arch.as_str().to_string(),
                arch_source: detected.arch_source,
                start_offset: ctx.start_offset,
                byte_len: ctx.bytes.len(),
                truncated: dis.truncated,
                warning: merge_opt_warn(detected.warning, dis.warning),
            };
            self.rows = rows;
            self.cache_key = Some(key);
            rebuilt = true;
        }

        if rebuilt || self.last_cursor != Some(ctx.cursor_offset) {
            let active = find_active_row(&self.rows, ctx.cursor_offset);
            self.active_row = active;
            self.row_scroll = compute_row_scroll(active, self.rows.len());
            self.last_cursor = Some(ctx.cursor_offset);
            self.agent_rep = format_agent_toon(&self.rows, &self.meta, ctx.cursor_offset);
        }
        Ok(())
    }

    pub fn line_count(&self) -> usize {
        self.rows.len().saturating_sub(self.row_scroll)
    }

    pub fn get_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        let abs_idx = self.row_scroll.checked_add(line_idx)?;
        let row = self.rows.get(abs_idx)?;
        match pane_idx {
            0 => {
                if self.active_row == Some(abs_idx) {
                    Some(row.addr_cursor.as_str())
                } else {
                    Some(row.addr_plain.as_str())
                }
            }
            1 => Some(row.bytes.as_str()),
            2 => Some(row.mnemonic.as_str()),
            3 => Some(row.operands.as_str()),
            _ => None,
        }
    }

    pub fn get_agent_representation(&self) -> &str {
        &self.agent_rep
    }
}

fn compute_source_head_hash(source: ByteSource<'_>) -> u64 {
    if !source.is_available() {
        return 0;
    }
    let mut buf = [0u8; SOURCE_HEAD_HASH_LEN];
    let n = source.read_at(0, &mut buf).unwrap_or(0);
    slice_hash(&buf[..n])
}

fn merge_opt_warn(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) if !x.is_empty() && !y.is_empty() => Some(format!("{}; {}", x, y)),
        (Some(x), _) if !x.is_empty() => Some(x),
        (_, Some(y)) if !y.is_empty() => Some(y),
        _ => None,
    }
}

fn make_banner_row(detected: &DetectedContainer) -> DisasmRow {
    let entry_hint = match (detected.entry_va, detected.entry_file_offset) {
        (Some(va), Some(off)) => format!("entry=0x{:x} jump :0x{:x}", va, off),
        (Some(va), None) => format!("entry=0x{:x} call detect_arch", va),
        _ => "call detect_arch for code regions".to_string(),
    };
    let label = sanitize_single_line_text(&format!(
        "[{} {}]",
        detected.format,
        detected.arch.as_str()
    ));
    DisasmRow {
        start_off: 0,
        end_off: 0,
        is_insn: false,
        addr_plain: label.clone(),
        addr_cursor: label,
        bytes: format!("regions={}", detected.code_regions.len()),
        mnemonic: "HINT".to_string(),
        operands: sanitize_single_line_text(&entry_hint),
    }
}

fn make_insn_row(insn: &DecodedInsn) -> DisasmRow {
    let mut ops = insn.operands.clone();
    if let Some(mem_va) = insn.mem_ref_va_raw {
        ops = sanitize_single_line_text(&format!("{} ; [0x{:x}]", ops, mem_va));
    }
    DisasmRow {
        start_off: insn.file_offset,
        end_off: insn.file_offset.saturating_add(insn.len as u64),
        is_insn: true,
        addr_plain: format!("  0x{:08x}", insn.va_raw),
        addr_cursor: format!("> 0x{:08x}", insn.va_raw),
        bytes: insn.bytes_hex.clone(),
        mnemonic: insn.mnemonic.clone(),
        operands: ops,
    }
}

fn build_view_rows(
    detected: &DetectedContainer,
    insns: &[DecodedInsn],
    start_offset: u64,
    truncated: bool,
) -> Vec<DisasmRow> {
    let mut rows = Vec::with_capacity(insns.len().saturating_add(2));
    if start_offset == 0 && detected.is_recognized_container() {
        rows.push(make_banner_row(detected));
    }
    for insn in insns {
        rows.push(make_insn_row(insn));
    }
    if truncated {
        rows.push(DisasmRow {
            start_off: u64::MAX,
            end_off: u64::MAX,
            is_insn: false,
            addr_plain: "  [truncated]".to_string(),
            addr_cursor: "  [truncated]".to_string(),
            bytes: String::new(),
            mnemonic: "MORE".to_string(),
            operands: format!("... capped at {} insns", MAX_VIEW_INSNS),
        });
    }
    if rows.is_empty() {
        let addr = format!("  0x{:08x}", start_offset);
        rows.push(DisasmRow {
            start_off: start_offset,
            end_off: start_offset,
            is_insn: false,
            addr_plain: addr.clone(),
            addr_cursor: addr,
            bytes: String::new(),
            mnemonic: "EMPTY".to_string(),
            operands: "no bytes available in slice".to_string(),
        });
    }
    rows
}

fn find_active_row(rows: &[DisasmRow], cursor_offset: u64) -> Option<usize> {
    let first_insn = rows.iter().position(|r| r.is_insn)?;
    let last_insn = rows.iter().rposition(|r| r.is_insn)?;
    let insn_slice = &rows[first_insn..=last_insn];
    if cursor_offset < insn_slice.first()?.start_off || cursor_offset >= insn_slice.last()?.end_off
    {
        return None;
    }
    let idx = insn_slice.partition_point(|r| r.end_off <= cursor_offset);
    if idx < insn_slice.len() {
        Some(first_insn + idx)
    } else {
        None
    }
}

fn compute_row_scroll(active_row: Option<usize>, total_rows: usize) -> usize {
    let Some(active) = active_row else {
        return 0;
    };
    if active <= VIEW_SCROLL_LEAD_ROWS || total_rows <= VIEW_MIN_ROWS_BEFORE_SCROLL {
        0
    } else {
        active
            .saturating_sub(VIEW_SCROLL_LEAD_ROWS)
            .min(total_rows.saturating_sub(1))
    }
}

fn format_agent_toon(rows: &[DisasmRow], meta: &CachedMeta, cursor_offset: u64) -> String {
    let cap = rows
        .len()
        .saturating_mul(TOON_ROW_ESTIMATE_BYTES)
        .saturating_add(TOON_HEADER_ESTIMATE_BYTES);
    let mut out = String::with_capacity(cap);
    out.push_str(&format!(
        "plugin: plugin.disassembler\narch: {}\narch_source: {}\noffset: 0x{:x}\ncursor_offset: 0x{:x}\nbytes_in_window: {}\ntruncated: {}\n",
        encode_toon_scalar(&meta.arch),
        encode_toon_scalar(meta.arch_source),
        meta.start_offset,
        cursor_offset,
        meta.byte_len,
        meta.truncated,
    ));
    if let Some(w) = &meta.warning {
        out.push_str("warning: ");
        out.push_str(&encode_toon_scalar(w));
        out.push('\n');
    }
    out.push_str(&format!(
        "rows[{}\t]{{address\tbytes\tmnemonic\toperands}}:\n",
        rows.len()
    ));
    for r in rows {
        out.push_str("  ");
        out.push_str(&encode_toon_scalar(r.addr_plain.trim()));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&r.bytes));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&r.mnemonic));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&r.operands));
        out.push('\n');
    }
    out
}

fn slice_hash(bytes: &[u8]) -> u64 {
    let mut acc: u64 = bytes.len() as u64;
    let (chunks, remainder) = bytes.as_chunks::<HASH_WORD_BYTES>();
    for &arr in chunks {
        let word = u64::from_le_bytes(arr);
        acc = (acc.rotate_left(HASH_ROTATE_BITS) ^ word).wrapping_mul(FXHASH_K);
    }
    for &b in remainder {
        acc = (acc.rotate_left(HASH_ROTATE_BITS) ^ u64::from(b)).wrapping_mul(FXHASH_K);
    }
    acc
}
