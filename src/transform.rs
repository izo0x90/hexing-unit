//! Core headless byte transform & carving engine for `derived://` slots (Stage 3B).
//!
//! Single Source of Truth shared across MCP (`derive_slot`), CLI (`derive`), and TUI (`gt`).
//! Strictly decoupled from UI/MCP/CLI layers with bounded memory, zip-bomb immunity,
//! fallible allocations, and zero-panic error reporting.

use std::io::{ErrorKind, Read};
use std::sync::Arc;

use base64::alphabet::{STANDARD as B64_STANDARD, URL_SAFE as B64_URL_SAFE};
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use flate2::bufread::{DeflateDecoder, GzDecoder, ZlibDecoder};
use hexing_plugin_sdk::text::sanitize_single_line_text;

use crate::backing::ByteRange;
use crate::config::{MAX_DERIVED_SLOT_LABEL_BYTES, MAX_DERIVED_SLOT_PRODUCER_BYTES};
pub use crate::transform_dsl::{
    parse_hex_key, parse_step_spec, parse_tui_derive_input, parse_utf8_key,
    validate_explicit_input_len,
};
use crate::transform_dsl::hex_nibble_value;
use crate::engine::FileEngine;
use crate::slots::{OpenSlotResult, SlotId, SlotOrigin};
use crate::toon::encode_hex_lower;
use crate::{Error, Result};

pub const MAX_TRANSFORM_STEPS: usize = 8;
pub const MAX_XOR_KEY_BYTES: usize = 4096;
pub const MAX_GZIP_MEMBERS: usize = 1024;
pub const DEFAULT_DERIVED_MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const HARD_MAX_DERIVED_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_DERIVED_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const HARD_MAX_DERIVED_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const TRANSFORM_DECOMPRESS_CHUNK_BYTES: usize = 16 * 1024;
pub const DERIVED_PREVIEW_BYTES: usize = 32;
pub const PRODUCER_XOR_PREVIEW_BYTES: usize = 8;

const HEX_NIBBLE_SHIFT: u8 = 4;
const BYTE_MODULUS: i32 = 256;
const ASCII_ALPHABET_LEN: i32 = 26;
const MAX_BIT_ROTATE: u8 = 7;
const GZIP_MAGIC_0: u8 = 0x1F;
const GZIP_MAGIC_1: u8 = 0x8B;
const GZIP_MAGIC_LEN: usize = 2;
const B64_GROUP_CHARS: usize = 4;
const B64_GROUP_BYTES: usize = 3;
const B64_CHUNK_IN_BYTES: usize = 16 * 1024;
const B64_CHUNK_OUT_BYTES: usize = (B64_CHUNK_IN_BYTES / B64_GROUP_CHARS) * B64_GROUP_BYTES;
const ELLIPSIS_BYTES: usize = 3;

/// Single composable transform step executed on an in-memory byte buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformStep {
    Slice,
    Xor { key: Vec<u8> },
    Rot { shift: i16, ascii_only: bool },
    Rol { bits: u8 },
    Ror { bits: u8 },
    Zlib,
    Gzip,
    Deflate,
    Base64 {
        url_safe: bool,
        ignore_whitespace: bool,
    },
    HexDecode,
}

impl TransformStep {
    /// Short ASCII op identifier used for auto-generated derived slot labels.
    pub fn short_name(&self) -> &'static str {
        match self {
            TransformStep::Slice => "slice",
            TransformStep::Xor { .. } => "xor",
            TransformStep::Rot { ascii_only: false, .. } => "rot",
            TransformStep::Rot { ascii_only: true, .. } => "rot_ascii",
            TransformStep::Rol { .. } => "rol",
            TransformStep::Ror { .. } => "ror",
            TransformStep::Zlib => "zlib",
            TransformStep::Gzip => "gzip",
            TransformStep::Deflate => "deflate",
            TransformStep::Base64 { .. } => "b64",
            TransformStep::HexDecode => "hex",
        }
    }

    /// Returns true if this step always produces output length == input length.
    pub fn is_same_length(&self) -> bool {
        matches!(
            self,
            TransformStep::Slice
                | TransformStep::Xor { .. }
                | TransformStep::Rot { .. }
                | TransformStep::Rol { .. }
                | TransformStep::Ror { .. }
        )
    }

    /// Canonical ASCII descriptor for `SlotOrigin::producer` (never embeds raw UTF-8 keys).
    pub fn canonical_descriptor(&self) -> String {
        match self {
            TransformStep::Slice => "slice".to_string(),
            TransformStep::Xor { key } => format_xor_producer(key),
            TransformStep::Rot { shift, ascii_only: false } => format!("rot({})", shift),
            TransformStep::Rot { shift, ascii_only: true } => format!("rot_ascii({})", shift),
            TransformStep::Rol { bits } => format!("rol({})", bits),
            TransformStep::Ror { bits } => format!("ror({})", bits),
            TransformStep::Zlib => "zlib".to_string(),
            TransformStep::Gzip => "gzip".to_string(),
            TransformStep::Deflate => "deflate".to_string(),
            TransformStep::Base64 { url_safe, ignore_whitespace } => match (url_safe, ignore_whitespace) {
                (false, true) => "base64".to_string(),
                (true, true) => "base64(url)".to_string(),
                (false, false) => "base64(strict)".to_string(),
                (true, false) => "base64(url,strict)".to_string(),
            },
            TransformStep::HexDecode => "hex_decode".to_string(),
        }
    }
}

/// Request parameters for `FileEngine::derive_slot`.
#[derive(Debug, Clone)]
pub struct DeriveSlotRequest {
    pub slot_id: Option<SlotId>,
    pub offset: u64,
    pub length: Option<u64>,
    pub steps: Vec<TransformStep>,
    pub label: Option<String>,
    pub focus: bool,
    pub max_output_bytes: usize,
}

/// Outcome returned by `FileEngine::derive_slot`.
#[derive(Debug, Clone)]
pub struct DeriveSlotOutcome {
    pub opened: OpenSlotResult,
    pub uri: String,
    pub source_slot_id: SlotId,
    pub source_start: u64,
    pub source_end: u64,
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub producer: String,
    pub stale_source: bool,
    pub preview_bytes: Vec<u8>,
    pub preview_truncated: bool,
}

/// Parsed TUI `gt` modal input specifying source range, pipeline steps, and optional label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTuiDerive {
    pub offset: u64,
    pub length: Option<u64>,
    pub steps: Vec<TransformStep>,
    pub label: Option<String>,
}

fn format_xor_producer(key: &[u8]) -> String {
    let shown = key.len().min(PRODUCER_XOR_PREVIEW_BYTES);
    let hex_part = encode_hex_lower(&key[..shown]);
    if key.len() > PRODUCER_XOR_PREVIEW_BYTES {
        format!("xor(hex:{}..[{}B])", hex_part, key.len())
    } else {
        format!("xor(hex:{})", hex_part)
    }
}

fn truncate_utf8_with_ellipsis(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let keep = max_bytes.saturating_sub(ELLIPSIS_BYTES);
    let mut end = 0usize;
    for (idx, ch) in raw.char_indices() {
        if idx + ch.len_utf8() > keep {
            break;
        }
        end = idx + ch.len_utf8();
    }
    let mut out = String::with_capacity(end + ELLIPSIS_BYTES);
    out.push_str(&raw[..end]);
    out.push_str("...");
    out
}

/// Builds a sanitized, ASCII-safe `SlotOrigin::producer` string guaranteed `<= 128` bytes.
pub fn format_pipeline_producer(steps: &[TransformStep]) -> String {
    let joined = if steps.is_empty() {
        "slice".to_string()
    } else {
        steps
            .iter()
            .map(TransformStep::canonical_descriptor)
            .collect::<Vec<_>>()
            .join("|")
    };
    let safe = sanitize_single_line_text(&joined);
    truncate_utf8_with_ellipsis(&safe, MAX_DERIVED_SLOT_PRODUCER_BYTES)
}

/// Generates a default derived slot label (`<op>_0x<offset>`) guaranteed `<= 128` bytes.
pub fn default_derived_label(steps: &[TransformStep], offset: u64) -> String {
    let op_name = steps.first().map(TransformStep::short_name).unwrap_or("slice");
    let raw = format!("{}_0x{:x}", op_name, offset);
    truncate_utf8_with_ellipsis(&raw, MAX_DERIVED_SLOT_LABEL_BYTES)
}

/// Executes a bounded transform pipeline on `input`, enforcing `max_output_bytes` on every step.
pub fn execute_pipeline(
    mut current: Vec<u8>,
    steps: &[TransformStep],
    max_output_bytes: usize,
    capped_by_ram_budget: bool,
) -> Result<Vec<u8>> {
    if steps.len() > MAX_TRANSFORM_STEPS {
        return Err(Error::InvalidOperation(format!(
            "Transform pipeline exceeds maximum of {} steps",
            MAX_TRANSFORM_STEPS
        )));
    }
    if steps.is_empty() {
        check_output_limit(current.len(), max_output_bytes, capped_by_ram_budget)?;
        current.shrink_to_fit();
        return Ok(current);
    }
    for step in steps {
        current = execute_single_step(current, step, max_output_bytes, capped_by_ram_budget)?;
        check_output_limit(current.len(), max_output_bytes, capped_by_ram_budget)?;
        if !step.is_same_length() {
            current.shrink_to_fit();
        }
    }
    current.shrink_to_fit();
    Ok(current)
}

fn check_output_limit(len: usize, limit: usize, capped_by_ram: bool) -> Result<()> {
    if len <= limit {
        return Ok(());
    }
    if capped_by_ram {
        return Err(Error::InvalidOperation(format!(
            "Memory budget exceeded: transform output ({} bytes) exceeds available slot RAM budget ({} bytes)",
            len, limit
        )));
    }
    Err(Error::InvalidOperation(format!(
        "Transform output exceeds max_output_bytes limit of {} bytes",
        limit
    )))
}

fn execute_single_step(
    mut current: Vec<u8>,
    step: &TransformStep,
    max_output_bytes: usize,
    capped_by_ram_budget: bool,
) -> Result<Vec<u8>> {
    if step.is_same_length() {
        check_output_limit(current.len(), max_output_bytes, capped_by_ram_budget)?;
    }
    match step {
        TransformStep::Slice => Ok(current),
        TransformStep::Xor { key } => {
            apply_xor_in_place(&mut current, key)?;
            Ok(current)
        }
        TransformStep::Rot { shift, ascii_only } => {
            apply_rot_in_place(&mut current, *shift, *ascii_only);
            Ok(current)
        }
        TransformStep::Rol { bits } => {
            validate_bit_rotate(*bits)?;
            for b in &mut current { *b = b.rotate_left(u32::from(*bits)); }
            Ok(current)
        }
        TransformStep::Ror { bits } => {
            validate_bit_rotate(*bits)?;
            for b in &mut current { *b = b.rotate_right(u32::from(*bits)); }
            Ok(current)
        }
        TransformStep::Zlib => {
            decompress_zlib(&current, max_output_bytes, capped_by_ram_budget)
        }
        TransformStep::Gzip => {
            decompress_gzip_members(&current, max_output_bytes, capped_by_ram_budget)
        }
        TransformStep::Deflate => {
            decompress_deflate(&current, max_output_bytes, capped_by_ram_budget)
        }
        TransformStep::Base64 { url_safe, ignore_whitespace } => {
            decode_base64_bounded(current, *url_safe, *ignore_whitespace, max_output_bytes, capped_by_ram_budget)
        }
        TransformStep::HexDecode => {
            decode_hex_bounded(&current, max_output_bytes, capped_by_ram_budget)
        }
    }
}

fn apply_xor_in_place(buf: &mut [u8], key: &[u8]) -> Result<()> {
    if key.is_empty() {
        return Err(Error::InvalidOperation("XOR key cannot be empty".to_string()));
    }
    for (idx, b) in buf.iter_mut().enumerate() {
        *b ^= key[idx % key.len()];
    }
    Ok(())
}

fn apply_rot_in_place(buf: &mut [u8], shift: i16, ascii_only: bool) {
    if !ascii_only {
        let delta = i32::from(shift).rem_euclid(BYTE_MODULUS) as u8;
        for b in buf.iter_mut() {
            *b = b.wrapping_add(delta);
        }
        return;
    }
    let delta = i32::from(shift).rem_euclid(ASCII_ALPHABET_LEN) as u8;
    for b in buf.iter_mut() {
        if b.is_ascii_uppercase() {
            let pos = (*b - b'A' + delta) % (ASCII_ALPHABET_LEN as u8);
            *b = b'A' + pos;
        } else if b.is_ascii_lowercase() {
            let pos = (*b - b'a' + delta) % (ASCII_ALPHABET_LEN as u8);
            *b = b'a' + pos;
        }
    }
}

fn validate_bit_rotate(bits: u8) -> Result<()> {
    if !(1..=MAX_BIT_ROTATE).contains(&bits) {
        return Err(Error::InvalidOperation(format!(
            "Bit rotate '{}' must be between 1 and {}",
            bits, MAX_BIT_ROTATE
        )));
    }
    Ok(())
}

/// Fallibly grows `out` so it can hold `additional` more bytes while strictly keeping
/// `out.capacity() <= max_output_bytes` (preventing 2x Vec doubling spikes past budget).
fn reserve_bounded(
    out: &mut Vec<u8>,
    additional: usize,
    max_output_bytes: usize,
    label: &str,
) -> Result<()> {
    let needed = out.len().saturating_add(additional);
    if out.capacity() >= needed {
        return Ok(());
    }
    let doubled = out.capacity().saturating_mul(2).max(needed);
    let target_cap = doubled.min(max_output_bytes);
    out.try_reserve_exact(target_cap.saturating_sub(out.len()))
        .map_err(|_| Error::InvalidOperation(format!("Failed to allocate {} output buffer", label)))
}

fn read_decoder_bounded<R: Read>(
    decoder: &mut R,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    capped_by_ram_budget: bool,
    label: &str,
) -> Result<()> {
    let mut chunk = [0u8; TRANSFORM_DECOMPRESS_CHUNK_BYTES];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let next_len = out.len().saturating_add(n);
                check_output_limit(next_len, max_output_bytes, capped_by_ram_budget)?;
                reserve_bounded(out, n, max_output_bytes, label)?;
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(Error::InvalidOperation(format!(
                    "{} decompression failed: {}",
                    label, err
                )));
            }
        }
    }
}

fn decompress_zlib(input: &[u8], max_out: usize, capped_by_ram: bool) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(Error::InvalidOperation("zlib input cannot be empty".to_string()));
    }
    let mut cursor = input;
    let mut decoder = ZlibDecoder::new(&mut cursor);
    let mut out = Vec::new();
    read_decoder_bounded(&mut decoder, &mut out, max_out, capped_by_ram, "zlib")?;
    Ok(out)
}

fn decompress_deflate(input: &[u8], max_out: usize, capped_by_ram: bool) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(Error::InvalidOperation("deflate input cannot be empty".to_string()));
    }
    let mut cursor = input;
    let mut decoder = DeflateDecoder::new(&mut cursor);
    let mut out = Vec::new();
    read_decoder_bounded(&mut decoder, &mut out, max_out, capped_by_ram, "deflate")?;
    Ok(out)
}

fn decompress_gzip_members(input: &[u8], max_out: usize, capped_by_ram: bool) -> Result<Vec<u8>> {
    if input.is_empty() {
        return Err(Error::InvalidOperation("gzip input cannot be empty".to_string()));
    }
    let mut cursor = input;
    let mut out = Vec::new();
    let mut members = 0usize;
    loop {
        members += 1;
        if members > MAX_GZIP_MEMBERS {
            return Err(Error::InvalidOperation(format!(
                "gzip stream exceeds maximum of {} concatenated members",
                MAX_GZIP_MEMBERS
            )));
        }
        let before = cursor.len();
        let mut decoder = GzDecoder::new(&mut cursor);
        read_decoder_bounded(&mut decoder, &mut out, max_out, capped_by_ram, "gzip")?;
        drop(decoder);
        if cursor.len() == before {
            return Err(Error::InvalidOperation("gzip decoder made zero progress".to_string()));
        }
        let has_next_member = cursor.len() >= GZIP_MAGIC_LEN
            && cursor[0] == GZIP_MAGIC_0
            && cursor[1] == GZIP_MAGIC_1;
        if !has_next_member {
            break;
        }
    }
    Ok(out)
}

fn decode_base64_bounded(
    mut input: Vec<u8>,
    url_safe: bool,
    ignore_whitespace: bool,
    max_out: usize,
    capped_by_ram: bool,
) -> Result<Vec<u8>> {
    if ignore_whitespace {
        input.retain(|b| !b.is_ascii_whitespace());
    }
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
    let engine = if url_safe {
        GeneralPurpose::new(&B64_URL_SAFE, cfg)
    } else {
        GeneralPurpose::new(&B64_STANDARD, cfg)
    };
    let mut out = Vec::new();
    let mut scratch = [0u8; B64_CHUNK_OUT_BYTES];
    let mut pos = 0usize;
    while pos < input.len() {
        let remaining = input.len() - pos;
        let take = remaining.min(B64_CHUNK_IN_BYTES);
        let chunk = &input[pos..pos + take];
        let written = engine
            .decode_slice(chunk, &mut scratch)
            .map_err(|e| Error::InvalidOperation(format!("base64 decode failed: {}", e)))?;
        // Only the final chunk may carry padding (fewer decoded bytes than full 4->3 ratio).
        if pos + take < input.len() && written != (take / B64_GROUP_CHARS) * B64_GROUP_BYTES {
            return Err(Error::InvalidOperation(
                "base64 decode failed: unexpected padding before end of input".to_string(),
            ));
        }
        check_output_limit(out.len().saturating_add(written), max_out, capped_by_ram)?;
        reserve_bounded(&mut out, written, max_out, "base64")?;
        out.extend_from_slice(&scratch[..written]);
        pos += take;
    }
    Ok(out)
}

fn decode_hex_bounded(input: &[u8], max_out: usize, capped_by_ram: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pending_hi: Option<u8> = None;
    for &b in input {
        if b.is_ascii_whitespace() || b == b':' || b == b',' {
            continue;
        }
        let nib = hex_nibble_value(b)?;
        match pending_hi.take() {
            None => pending_hi = Some(nib),
            Some(hi) => {
                check_output_limit(out.len().saturating_add(1), max_out, capped_by_ram)?;
                reserve_bounded(&mut out, 1, max_out, "hex")?;
                out.push((hi << HEX_NIBBLE_SHIFT) | nib);
            }
        }
    }
    if pending_hi.is_some() {
        return Err(Error::InvalidOperation(
            "hex_decode input contains an odd number of hex digits".to_string(),
        ));
    }
    Ok(out)
}

impl FileEngine {
    /// Carves `[req.offset, req.offset + len)` from `req.slot_id` (or Focus Slot), runs the
    /// bounded transform pipeline in memory, and registers a first-class `derived://` slot.
    fn prepare_derive_request(
        &mut self,
        req: &DeriveSlotRequest,
    ) -> Result<(Vec<TransformStep>, String, String, usize, bool)> {
        let steps = if req.steps.is_empty() {
            vec![TransformStep::Slice]
        } else {
            req.steps.clone()
        };
        if steps.len() > MAX_TRANSFORM_STEPS {
            return Err(Error::InvalidOperation(format!(
                "Transform pipeline exceeds maximum of {} steps",
                MAX_TRANSFORM_STEPS
            )));
        }
        if req.max_output_bytes == 0 || req.max_output_bytes > HARD_MAX_DERIVED_OUTPUT_BYTES {
            return Err(Error::InvalidOperation(format!(
                "max_output_bytes must be between 1 and {} bytes",
                HARD_MAX_DERIVED_OUTPUT_BYTES
            )));
        }
        let producer = format_pipeline_producer(&steps);
        let label = req
            .label
            .clone()
            .unwrap_or_else(|| default_derived_label(&steps, req.offset));
        let budget_cap = self
            .slots
            .preflight_derived_slot_budget(&label, &producer, req.focus)?;
        let budget_cap_usize = usize::try_from(budget_cap).unwrap_or(usize::MAX);
        let effective_max_out = req.max_output_bytes.min(budget_cap_usize);
        let capped_by_ram = budget_cap_usize < req.max_output_bytes;
        Ok((steps, producer, label, effective_max_out, capped_by_ram))
    }

    pub fn derive_slot(&mut self, req: &DeriveSlotRequest) -> Result<DeriveSlotOutcome> {
        let (source_slot_id, read_len) =
            self.resolve_derive_source_window(req.slot_id, req.offset, req.length)?;
        let (steps, producer, label, effective_max_out, capped_by_ram) =
            self.prepare_derive_request(req)?;
        if steps.first().is_some_and(TransformStep::is_same_length) {
            check_output_limit(read_len, effective_max_out, capped_by_ram)?;
        }

        let slice = self.read_slot_slice(
            Some(source_slot_id),
            req.offset,
            read_len,
            HARD_MAX_DERIVED_INPUT_BYTES,
        )?;
        let actual_in = slice.bytes.len();
        let stale_source = slice.stale;
        let source_end = req.offset.saturating_add(actual_in as u64);

        let output = execute_pipeline(slice.bytes, &steps, effective_max_out, capped_by_ram)?;
        let output_bytes = output.len();
        let preview_len = output_bytes.min(DERIVED_PREVIEW_BYTES);
        let preview_bytes = output[..preview_len].to_vec();
        let preview_truncated = output_bytes > DERIVED_PREVIEW_BYTES;

        let origin = SlotOrigin {
            source_slot: Some(source_slot_id),
            source_range: Some(ByteRange::bounded(req.offset, source_end)),
            producer: producer.clone(),
        };
        let opened = self.open_derived_slot_prechecked(&label, Arc::new(output), origin, req.focus)?;
        let uri = self
            .slots
            .resolve_target(Some(opened.slot_id))
            .map(|s| s.path.display().to_string())
            .unwrap_or_default();

        Ok(DeriveSlotOutcome {
            opened,
            uri,
            source_slot_id,
            source_start: req.offset,
            source_end,
            input_bytes: actual_in,
            output_bytes,
            producer,
            stale_source,
            preview_bytes,
            preview_truncated,
        })
    }

    fn resolve_derive_source_window(
        &mut self,
        slot_id: Option<SlotId>,
        offset: u64,
        explicit_len: Option<u64>,
    ) -> Result<(SlotId, usize)> {
        let resolved_id = self.slots.resolve_target(slot_id)?.id;
        if let Ok(slot) = self.slots.resolve_target_mut(Some(resolved_id)) {
            let _ = slot.check_freshness();
        }
        let file_size = self.slots.resolve_target(Some(resolved_id))?.file_size();
        if offset > file_size {
            return Err(Error::InvalidOperation(format!(
                "offset 0x{:x} exceeds source file size ({} bytes)",
                offset, file_size
            )));
        }
        let remaining = file_size.saturating_sub(offset);
        let actual = match explicit_len {
            Some(req_len) => {
                validate_explicit_input_len(req_len)?;
                if remaining == 0 {
                    return Err(Error::InvalidOperation(format!(
                        "offset 0x{:x} is at EOF ({} bytes)",
                        offset, file_size
                    )));
                }
                req_len.min(remaining) as usize
            }
            None => {
                if remaining > DEFAULT_DERIVED_MAX_INPUT_BYTES as u64 {
                    return Err(Error::InvalidOperation(format!(
                        "remaining {} bytes from offset 0x{:x} exceeds default omitted-length cap ({} bytes); specify explicit length",
                        remaining, offset, DEFAULT_DERIVED_MAX_INPUT_BYTES
                    )));
                }
                remaining as usize
            }
        };
        Ok((resolved_id, actual))
    }
}
