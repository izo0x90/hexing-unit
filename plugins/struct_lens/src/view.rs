//! 5-pane TUI / MCP declarative struct viewport (`Field | Offset | Type | Raw | Value`) with
//! auto-template detection, cursor-anchored Raw Scalar Probe fallback, content-hash caching,
//! narrowest-span linear cursor tracking, and tab-delimited Pure-TOON agent representation.

use hexing_plugin_sdk::{ByteSource, TransformContext};
use hexing_plugin_sdk::abi::FFIPaneMetadata;
use hexing_plugin_sdk::text::{encode_toon_scalar, sanitize_single_line_text};

use crate::eval::{EvalOutput, EvaluatedField, evaluate_schema_with_source};
use crate::format::{
    FieldStatus, clamp_display_text, format_ascii_str, format_f32, format_f64, format_hex_preview,
};
use crate::schema::{Endian, MAX_EVAL_ROWS, MAX_SLICE_BYTES};
use crate::templates::detect_template;

pub const VIEW_COLS: usize = 64;
const PROBE_ASCII_LEN: usize = 16;
const PROBE_U16_LEN: usize = 2;
const PROBE_U32_LEN: usize = 4;
const PROBE_U64_LEN: usize = 8;
const PROBE_INITIAL_ROWS: usize = 14;
const SOURCE_HEAD_HASH_LEN: usize = 64;

const PANE_WEIGHT_FIELD: u64 = 3;
const PANE_WIDTH_OFFSET: u64 = 12;
const PANE_WIDTH_TYPE: u64 = 10;
const PANE_WEIGHT_RAW: u64 = 2;
const PANE_WEIGHT_VALUE: u64 = 3;

const HASH_WORD_BYTES: usize = 8;
const HASH_ROTATE_BITS: u32 = 5;
const FXHASH_K: u64 = 0x517c_c1b7_2722_0a95;
const VIEW_SCROLL_LEAD_ROWS: usize = 4;
const VIEW_MIN_ROWS_BEFORE_SCROLL: usize = 20;
const TOON_ROW_ESTIMATE_BYTES: usize = 80;
const TOON_HEADER_ESTIMATE_BYTES: usize = 220;

pub static STRUCT_LENS_PANES: &[FFIPaneMetadata] = &[
    FFIPaneMetadata::proportional("field", "Field", PANE_WEIGHT_FIELD, true),
    FFIPaneMetadata::fixed("offset", "Offset", PANE_WIDTH_OFFSET, true),
    FFIPaneMetadata::fixed("type", "Type", PANE_WIDTH_TYPE, true),
    FFIPaneMetadata::proportional("raw", "Raw", PANE_WEIGHT_RAW, true),
    FFIPaneMetadata::proportional("value", "Value", PANE_WEIGHT_VALUE, false),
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
struct LensRow {
    start_off: u64,
    end_off: u64,
    is_field: bool,
    field_plain: String,
    field_cursor: String,
    offset: String,
    field_type: String,
    raw: String,
    value: String,
}

#[derive(Debug, Clone, Default)]
struct CachedMeta {
    template_id: String,
    is_probe: bool,
    start_offset: u64,
    byte_len: usize,
    truncated: bool,
    warning: Option<String>,
}

#[derive(Debug, Default)]
pub struct StructLensViewportState {
    cache_key: Option<CacheKey>,
    last_cursor: Option<u64>,
    last_probe_anchor: Option<u64>,
    meta: CachedMeta,
    rows: Vec<LensRow>,
    active_row: Option<usize>,
    row_scroll: usize,
    agent_rep: String,
}

impl StructLensViewportState {
    pub fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        let hash_window = &ctx.bytes[..ctx.bytes.len().min(MAX_SLICE_BYTES)];
        let key = CacheKey {
            start_offset: ctx.start_offset,
            len: ctx.bytes.len(),
            content_hash: slice_hash(hash_window),
            source_available: ctx.source.is_available(),
            source_total_len: ctx.source.total_len(),
            source_head_hash: compute_source_head_hash(ctx.source),
        };
        let mut rebuilt = false;
        let (anchor, cursor_in_window) = compute_probe_anchor(ctx.start_offset, ctx.bytes.len(), ctx.cursor_offset);

        if self.cache_key != Some(key) {
            if let Some(tpl) = detect_template(ctx.bytes, ctx.start_offset) {
                let eval = evaluate_schema_with_source(&tpl.schema, ctx.bytes, ctx.start_offset, None, MAX_EVAL_ROWS, ctx.source);
                self.rows = build_template_rows(tpl.id, &eval);
                self.meta = CachedMeta {
                    template_id: tpl.id.to_string(),
                    is_probe: false,
                    start_offset: ctx.start_offset,
                    byte_len: ctx.bytes.len(),
                    truncated: eval.truncated,
                    warning: eval.warning,
                };
                self.last_probe_anchor = None;
            } else {
                self.rows = build_raw_probe_rows(ctx.bytes, ctx.start_offset, anchor, cursor_in_window);
                self.meta = CachedMeta {
                    template_id: "raw_probe".to_string(),
                    is_probe: true,
                    start_offset: ctx.start_offset,
                    byte_len: ctx.bytes.len(),
                    truncated: false,
                    warning: None,
                };
                self.last_probe_anchor = Some(anchor);
            }
            self.cache_key = Some(key);
            rebuilt = true;
        } else if self.meta.is_probe && self.last_probe_anchor != Some(anchor) {
            self.rows = build_raw_probe_rows(ctx.bytes, ctx.start_offset, anchor, cursor_in_window);
            self.last_probe_anchor = Some(anchor);
            rebuilt = true;
        }

        if rebuilt || self.last_cursor != Some(ctx.cursor_offset) {
            let active = find_narrowest_active_row(&self.rows, ctx.cursor_offset);
            self.active_row = active;
            self.row_scroll = compute_row_scroll(active, &self.rows, ctx.cursor_offset, self.row_scroll, rebuilt);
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
                    Some(row.field_cursor.as_str())
                } else {
                    Some(row.field_plain.as_str())
                }
            }
            1 => Some(row.offset.as_str()),
            2 => Some(row.field_type.as_str()),
            3 => Some(row.raw.as_str()),
            4 => Some(row.value.as_str()),
            _ => None,
        }
    }

    pub fn get_agent_representation(&self) -> &str {
        &self.agent_rep
    }
}

fn compute_probe_anchor(start_offset: u64, byte_len: usize, cursor_offset: u64) -> (u64, bool) {
    let end = start_offset.saturating_add(byte_len as u64);
    if byte_len > 0 && cursor_offset >= start_offset && cursor_offset < end {
        (cursor_offset, true)
    } else {
        (start_offset, false)
    }
}

fn build_template_rows(template_id: &str, eval: &EvalOutput) -> Vec<LensRow> {
    let mut rows = Vec::with_capacity(eval.fields.len().saturating_add(2));
    let banner = sanitize_single_line_text(&format!("[{}]", template_id));
    let summary = format!(
        "endian={} consumed={}B assert={}/{}",
        eval.endian.as_str(),
        eval.bytes_consumed,
        eval.valid_assertions,
        eval.valid_assertions.saturating_add(eval.failed_assertions)
    );
    rows.push(LensRow {
        start_off: 0,
        end_off: 0,
        is_field: false,
        field_plain: banner.clone(),
        field_cursor: banner,
        offset: format!("0x{:08x}", eval.slice_offset),
        field_type: "SCHEMA".to_string(),
        raw: format!("{} fields", eval.fields.len()),
        value: sanitize_single_line_text(&summary),
    });

    for f in &eval.fields {
        rows.push(field_to_lens_row(f));
    }

    if eval.truncated {
        let warn = eval
            .warning
            .as_deref()
            .unwrap_or("evaluation truncated at safety limit");
        rows.push(LensRow {
            start_off: u64::MAX,
            end_off: u64::MAX,
            is_field: false,
            field_plain: "  [truncated]".to_string(),
            field_cursor: "  [truncated]".to_string(),
            offset: String::new(),
            field_type: "MORE".to_string(),
            raw: String::new(),
            value: clamp_display_text(warn),
        });
    }
    rows
}

fn field_to_lens_row(f: &EvaluatedField) -> LensRow {
    let value = match f.status {
        FieldStatus::Ok => f.value.clone(),
        other => {
            if f.note.is_empty() {
                format!("{} [{}]", f.value, other.as_str())
            } else if f.value.is_empty() {
                format!("[{}] {}", other.as_str(), f.note)
            } else {
                format!("{} [{}] ({})", f.value, other.as_str(), f.note)
            }
        }
    };
    LensRow {
        start_off: f.start_off,
        end_off: f.end_off,
        is_field: true,
        field_plain: format!("  {}", f.path),
        field_cursor: format!("> {}", f.path),
        offset: format!("0x{:08x}", f.start_off),
        field_type: f.field_type.clone(),
        raw: f.raw_hex.clone(),
        value: clamp_display_text(&value),
    }
}

fn push_probe_row(
    rows: &mut Vec<LensRow>,
    name: &str,
    anchor: u64,
    field_type: &str,
    slice: &[u8],
    value: String,
) {
    rows.push(LensRow {
        start_off: anchor,
        end_off: anchor.saturating_add(slice.len() as u64),
        is_field: true,
        field_plain: format!("  {}", name),
        field_cursor: format!("> {}", name),
        offset: format!("0x{:08x}", anchor),
        field_type: field_type.to_string(),
        raw: format_hex_preview(slice, slice.len()),
        value: clamp_display_text(&value),
    });
}

fn build_raw_probe_rows(
    bytes: &[u8],
    start_offset: u64,
    anchor: u64,
    cursor_in_window: bool,
) -> Vec<LensRow> {
    let mut rows = Vec::with_capacity(PROBE_INITIAL_ROWS);
    let banner = "[raw probe — call apply_schema]".to_string();
    let probe_desc = if cursor_in_window {
        "live scalar probe at cursor"
    } else {
        "cursor outside window; probing slice start"
    };
    rows.push(LensRow {
        start_off: 0,
        end_off: 0,
        is_field: false,
        field_plain: banner.clone(),
        field_cursor: banner,
        offset: format!("0x{:08x}", anchor),
        field_type: "PROBE".to_string(),
        raw: format!("{}B avail", bytes.len()),
        value: probe_desc.to_string(),
    });

    let rel = usize::try_from(anchor.saturating_sub(start_offset)).unwrap_or(bytes.len());
    let Some(tail) = bytes.get(rel..) else {
        return rows;
    };
    if tail.is_empty() {
        rows.push(LensRow {
            start_off: anchor,
            end_off: anchor,
            is_field: false,
            field_plain: "  [empty]".to_string(),
            field_cursor: "  [empty]".to_string(),
            offset: format!("0x{:08x}", anchor),
            field_type: "EMPTY".to_string(),
            raw: String::new(),
            value: "no bytes available in slice".to_string(),
        });
        return rows;
    }

    push_probe_row(&mut rows, "u8", anchor, "u8", &tail[..1], format!("{} (0x{:02x})", tail[0], tail[0]));
    push_probe_row(&mut rows, "i8", anchor, "i8", &tail[..1], format!("{}", tail[0] as i8));
    push_probe_multi_byte(&mut rows, anchor, tail);
    let ascii_slice = &tail[..tail.len().min(PROBE_ASCII_LEN)];
    push_probe_row(
        &mut rows,
        "ascii16",
        anchor,
        &format!("ascii[{}]", ascii_slice.len()),
        ascii_slice,
        format_ascii_str(ascii_slice, false),
    );
    rows
}

fn push_probe_multi_byte(rows: &mut Vec<LensRow>, anchor: u64, tail: &[u8]) {
    if let Some(s) = tail.get(..PROBE_U16_LEN)
        && let Ok(arr) = <[u8; PROBE_U16_LEN]>::try_from(s)
    {
        let le = u16::from_le_bytes(arr);
        let be = u16::from_be_bytes(arr);
        push_probe_row(rows, "u16le", anchor, "u16le", s, format!("{} (0x{:04x})", le, le));
        push_probe_row(rows, "u16be", anchor, "u16be", s, format!("{} (0x{:04x})", be, be));
    }
    if let Some(s) = tail.get(..PROBE_U32_LEN)
        && let Ok(arr) = <[u8; PROBE_U32_LEN]>::try_from(s)
    {
        let le = u32::from_le_bytes(arr);
        let be = u32::from_be_bytes(arr);
        push_probe_row(rows, "u32le", anchor, "u32le", s, format!("{} (0x{:08x})", le, le));
        push_probe_row(rows, "u32be", anchor, "u32be", s, format!("{} (0x{:08x})", be, be));
        push_probe_row(rows, "f32le", anchor, "f32le", s, format_f32(&arr, Endian::Le).unwrap_or_default());
    }
    if let Some(s) = tail.get(..PROBE_U64_LEN)
        && let Ok(arr) = <[u8; PROBE_U64_LEN]>::try_from(s)
    {
        let le = u64::from_le_bytes(arr);
        let be = u64::from_be_bytes(arr);
        push_probe_row(rows, "u64le", anchor, "u64le", s, format!("{} (0x{:016x})", le, le));
        push_probe_row(rows, "u64be", anchor, "u64be", s, format!("{} (0x{:016x})", be, be));
        push_probe_row(rows, "f64le", anchor, "f64le", s, format_f64(&arr, Endian::Le).unwrap_or_default());
    }
}

/// Linear O(n) scan selecting the narrowest field row covering `cursor_offset`.
/// Works cleanly even with out-of-order `offset` jumps, overlapping fields, and `restore_cursor`.
fn find_narrowest_active_row(rows: &[LensRow], cursor_offset: u64) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (idx, row) in rows.iter().enumerate() {
        if !row.is_field || row.end_off <= row.start_off {
            continue;
        }
        if cursor_offset >= row.start_off && cursor_offset < row.end_off {
            let span = row.end_off - row.start_off;
            let replace = match best {
                None => true,
                Some((_, best_span)) => span < best_span,
            };
            if replace {
                best = Some((idx, span));
            }
        }
    }
    best.map(|(idx, _)| idx)
}

fn compute_row_scroll(
    active: Option<usize>,
    rows: &[LensRow],
    cursor_offset: u64,
    prev_scroll: usize,
    rebuilt: bool,
) -> usize {
    let total_rows = rows.len();
    if total_rows <= VIEW_MIN_ROWS_BEFORE_SCROLL {
        return 0;
    }
    let max_scroll = total_rows.saturating_sub(VIEW_MIN_ROWS_BEFORE_SCROLL);
    match active {
        Some(idx) => idx.saturating_sub(VIEW_SCROLL_LEAD_ROWS).min(max_scroll),
        None => {
            if rebuilt {
                return 0;
            }
            let first_field_start = rows.iter().find(|r| r.is_field).map(|r| r.start_off);
            if first_field_start.is_some_and(|start| cursor_offset < start) {
                0
            } else {
                prev_scroll.min(max_scroll)
            }
        }
    }
}

fn format_agent_toon(rows: &[LensRow], meta: &CachedMeta, cursor_offset: u64) -> String {
    let mut out = String::with_capacity(
        TOON_HEADER_ESTIMATE_BYTES.saturating_add(rows.len().saturating_mul(TOON_ROW_ESTIMATE_BYTES)),
    );
    out.push_str("plugin: plugin.struct_lens\n");
    out.push_str("template: ");
    out.push_str(&encode_toon_scalar(&meta.template_id));
    out.push('\n');
    out.push_str(&format!("offset: 0x{:x}\n", meta.start_offset));
    out.push_str(&format!("cursor_offset: 0x{:x}\n", cursor_offset));
    out.push_str(&format!("bytes_in_window: {}\n", meta.byte_len));
    out.push_str(&format!("truncated: {}\n", meta.truncated));
    if let Some(warn) = &meta.warning {
        out.push_str("warning: ");
        out.push_str(&encode_toon_scalar(warn));
        out.push('\n');
    }
    out.push_str(&format!(
        "rows[{}\t]{{field\toffset\ttype\traw\tvalue}}:\n",
        rows.len()
    ));
    for row in rows {
        out.push_str("  ");
        out.push_str(&encode_toon_scalar(row.field_plain.trim()));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.offset));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.field_type));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.raw));
        out.push('\t');
        out.push_str(&encode_toon_scalar(&row.value));
        out.push('\n');
    }
    out
}

fn slice_hash(bytes: &[u8]) -> u64 {
    let mut h = (bytes.len() as u64).wrapping_mul(FXHASH_K);
    let (chunks, remainder) = bytes.as_chunks::<HASH_WORD_BYTES>();
    for &word in chunks {
        h = (h.rotate_left(HASH_ROTATE_BITS) ^ u64::from_le_bytes(word)).wrapping_mul(FXHASH_K);
    }
    for &b in remainder {
        h = (h.rotate_left(HASH_ROTATE_BITS) ^ u64::from(b)).wrapping_mul(FXHASH_K);
    }
    h
}

fn compute_source_head_hash(source: ByteSource<'_>) -> u64 {
    if !source.is_available() {
        return 0;
    }
    let mut buf = [0u8; SOURCE_HEAD_HASH_LEN];
    let n = source.read_at(0, &mut buf).unwrap_or(0);
    slice_hash(&buf[..n])
}
