//! Core headless Single-Source-of-Truth Live Data Inspector (`src/inspector.rs`).
//!
//! Captures a stack-allocated 8-byte window at the active cursor using strictly
//! `SIGBUS`-safe, zero-allocation read paths across `HeapSnapshot`, `Mmap`,
//! `PagedPread`, `PinnedRegion`, and `derived://` slots. Decodes all standard
//! Little-Endian and Big-Endian scalars with exact EOF `Option<T>` semantics,
//! terminal-safe UTF-8 scalar inspection (reusing `hexing_plugin_sdk::text`),
//! width-bounded IEEE-754 float formatting, and `O(log N)` peer-diff resolution.

use std::fmt::{self, Write as _};

use hexing_plugin_sdk::text::is_bidi_or_zero_width;
use unicode_width::UnicodeWidthChar;

use crate::backing::BackingKind;
use crate::diff_stream::{DiffRun, StreamDiffResult};
use crate::transformer::DiffHighlightRange;
use crate::engine::{CompareState, FileEngine};
use crate::slots::{FileSlot, SlotId};

/// Stack window size in bytes (covers up to `u64`/`i64`/`f64`).
pub const INSPECTOR_WINDOW_BYTES: usize = 8;
const UTF8_MAX_BYTES: usize = 4;
const SIZE_U16: usize = 2;
const SIZE_U32: usize = 4;
const SIZE_U64: usize = 8;
const FLOAT_SCI_MIN: f64 = 1e-3;
const FLOAT_SCI_MAX: f64 = 1e7;
const FLOAT_STACK_CAP: usize = 48;
const FLOAT_PREC_STANDARD: usize = 3;
const FLOAT_PREC_WIDE: usize = 5;
const FLOAT_FIXED_PREC_STANDARD: usize = 4;
const FLOAT_FIXED_PREC_WIDE: usize = 6;
const UNICODE_WIDTH_SINGLE: usize = 1;
const UNICODE_WIDTH_DOUBLE: usize = 2;

/// Sanitized UTF-8 scalar inspection at offset 0 of the inspector window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utf8Inspection {
    /// 0 bytes available (empty file or `offset >= file_size`).
    Empty,
    /// Valid UTF-8 scalar of `byte_len` (`1..=4`) bytes.
    Valid { ch: char, byte_len: u8 },
    /// Invalid leading byte or truncated multi-byte sequence at EOF.
    Invalid {
        lead_byte: u8,
        truncated_at_eof: bool,
    },
}

/// Active-diff peer context when `CompareState` covers the Focus Slot at the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerDiffInfo {
    pub focus_slot: SlotId,
    pub peer_slot: SlotId,
    pub peer_offset: Option<u64>,
    pub peer_byte: Option<u8>,
    pub is_tail: bool,
}

/// Stack-only scalar snapshot at a single cursor offset (zero heap allocations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataInspectorSnapshot {
    pub offset: u64,
    pub file_size: u64,
    pub bytes: [u8; INSPECTOR_WINDOW_BYTES],
    pub len: u8,
    pub read_error: bool,
    pub peer_diff: Option<PeerDiffInfo>,
}

impl DataInspectorSnapshot {
    /// Constructs an empty snapshot (0-byte file or offset past EOF).
    #[inline]
    pub const fn empty(offset: u64, file_size: u64) -> Self {
        Self {
            offset,
            file_size,
            bytes: [0u8; INSPECTOR_WINDOW_BYTES],
            len: 0,
            read_error: false,
            peer_diff: None,
        }
    }

    /// Constructs a snapshot directly from an in-memory byte slice (primarily for headless/unit tests).
    pub fn from_bytes(offset: u64, file_size: u64, src: &[u8]) -> Self {
        let mut bytes = [0u8; INSPECTOR_WINDOW_BYTES];
        let count = src.len().min(INSPECTOR_WINDOW_BYTES);
        bytes[..count].copy_from_slice(&src[..count]);
        Self {
            offset,
            file_size,
            bytes,
            len: count as u8,
            read_error: false,
            peer_diff: None,
        }
    }

    #[inline]
    pub fn valid_bytes(&self) -> &[u8] {
        let n = (self.len as usize).min(INSPECTOR_WINDOW_BYTES);
        &self.bytes[..n]
    }

    #[inline]
    pub fn u8_val(&self) -> Option<u8> {
        (self.len >= 1).then_some(self.bytes[0])
    }

    #[inline]
    pub fn i8_val(&self) -> Option<i8> {
        self.u8_val().map(|b| b as i8)
    }

    #[inline]
    pub fn u16_le(&self) -> Option<u16> {
        self.bytes_2().map(u16::from_le_bytes)
    }

    #[inline]
    pub fn u16_be(&self) -> Option<u16> {
        self.bytes_2().map(u16::from_be_bytes)
    }

    #[inline]
    pub fn i16_le(&self) -> Option<i16> {
        self.bytes_2().map(i16::from_le_bytes)
    }

    #[inline]
    pub fn i16_be(&self) -> Option<i16> {
        self.bytes_2().map(i16::from_be_bytes)
    }

    #[inline]
    pub fn u32_le(&self) -> Option<u32> {
        self.bytes_4().map(u32::from_le_bytes)
    }

    #[inline]
    pub fn u32_be(&self) -> Option<u32> {
        self.bytes_4().map(u32::from_be_bytes)
    }

    #[inline]
    pub fn i32_le(&self) -> Option<i32> {
        self.bytes_4().map(i32::from_le_bytes)
    }

    #[inline]
    pub fn i32_be(&self) -> Option<i32> {
        self.bytes_4().map(i32::from_be_bytes)
    }

    #[inline]
    pub fn u64_le(&self) -> Option<u64> {
        self.bytes_8().map(u64::from_le_bytes)
    }

    #[inline]
    pub fn u64_be(&self) -> Option<u64> {
        self.bytes_8().map(u64::from_be_bytes)
    }

    #[inline]
    pub fn i64_le(&self) -> Option<i64> {
        self.bytes_8().map(i64::from_le_bytes)
    }

    #[inline]
    pub fn i64_be(&self) -> Option<i64> {
        self.bytes_8().map(i64::from_be_bytes)
    }

    #[inline]
    pub fn f32_le(&self) -> Option<f32> {
        self.bytes_4().map(f32::from_le_bytes)
    }

    #[inline]
    pub fn f32_be(&self) -> Option<f32> {
        self.bytes_4().map(f32::from_be_bytes)
    }

    #[inline]
    pub fn f64_le(&self) -> Option<f64> {
        self.bytes_8().map(f64::from_le_bytes)
    }

    #[inline]
    pub fn f64_be(&self) -> Option<f64> {
        self.bytes_8().map(f64::from_be_bytes)
    }

    /// Inspects the leading UTF-8 scalar at offset 0 of this snapshot.
    pub fn utf8(&self) -> Utf8Inspection {
        let valid = self.valid_bytes();
        if valid.is_empty() {
            return Utf8Inspection::Empty;
        }
        let window = &valid[..valid.len().min(UTF8_MAX_BYTES)];
        match std::str::from_utf8(window) {
            Ok(s) => match s.chars().next() {
                Some(ch) => Utf8Inspection::Valid {
                    ch,
                    byte_len: ch.len_utf8() as u8,
                },
                None => Utf8Inspection::Empty,
            },
            Err(err) if err.valid_up_to() > 0 => {
                let prefix = &window[..err.valid_up_to()];
                match std::str::from_utf8(prefix).ok().and_then(|s| s.chars().next()) {
                    Some(ch) => Utf8Inspection::Valid {
                        ch,
                        byte_len: ch.len_utf8() as u8,
                    },
                    None => Utf8Inspection::Invalid {
                        lead_byte: valid[0],
                        truncated_at_eof: false,
                    },
                }
            }
            Err(err) => Utf8Inspection::Invalid {
                lead_byte: valid[0],
                truncated_at_eof: err.error_len().is_none(),
            },
        }
    }

    #[inline]
    const fn bytes_2(&self) -> Option<[u8; SIZE_U16]> {
        if (self.len as usize) < SIZE_U16 {
            return None;
        }
        Some([self.bytes[0], self.bytes[1]])
    }

    #[inline]
    const fn bytes_4(&self) -> Option<[u8; SIZE_U32]> {
        if (self.len as usize) < SIZE_U32 {
            return None;
        }
        Some([self.bytes[0], self.bytes[1], self.bytes[2], self.bytes[3]])
    }

    #[inline]
    const fn bytes_8(&self) -> Option<[u8; SIZE_U64]> {
        if (self.len as usize) < SIZE_U64 {
            return None;
        }
        Some(self.bytes)
    }
}

/// Captures a `SIGBUS`-safe, zero-allocation [`DataInspectorSnapshot`] for the Focus Slot
/// at `engine.cursor_offset`, including optional peer-diff context when `compare_state` is active.
pub fn inspect_focus_slot(engine: &FileEngine) -> Option<DataInspectorSnapshot> {
    let slot = engine.slots.focus_slot_ref()?;
    let offset = engine.cursor_offset;
    let mut snap = inspect_slot_at(slot, offset);
    if let Some(cs) = engine.compare_state.as_ref() {
        snap.peer_diff = resolve_peer_diff(engine, cs, slot.id, offset);
    }
    Some(snap)
}

/// Captures a `SIGBUS`-safe, zero-allocation [`DataInspectorSnapshot`] for `slot` at `offset`.
///
/// Strictly avoids `active_viewport_bytes()` (which can read stale pins or unguarded `Mmap`):
/// 1. Fresh `PinnedRegion` in private RAM (1 `fstat` syscall, 0 read syscalls, `SIGBUS`-immune).
/// 2. `HeapSnapshot` direct read (0 syscalls, works across viewport edges).
/// 3. Fresh `PagedPread` viewport cache when `!slot.stale && !needs_viewport_resync()`.
/// 4. `BackingReadHandle::read_at_guarded` (`fstat` guard + `pread` fallback on `Mmap` truncation).
enum PinProbe<'a> {
    Hit(&'a [u8]),
    StaleOnDisk,
    Miss,
}

fn probe_verified_fresh_pin<'a>(slot: &'a FileSlot, offset: u64, need: usize) -> PinProbe<'a> {
    if slot.stale || slot.pinned_regions.is_empty() {
        return PinProbe::Miss;
    }
    let Some(backing) = slot.view.backing() else {
        return PinProbe::Miss;
    };
    let disk_fp = match backing.probe_disk_fingerprint() {
        Ok(Some(fp)) => fp,
        Ok(None) => return PinProbe::Miss,
        Err(_) => return PinProbe::StaleOnDisk,
    };
    if disk_fp != *backing.live_fingerprint() {
        return PinProbe::StaleOnDisk;
    }
    let clamped = (need as u64).min(disk_fp.len.saturating_sub(offset)) as usize;
    if clamped == 0 {
        return PinProbe::Miss;
    }
    for pin in &slot.pinned_regions {
        if pin.is_stale(&disk_fp) {
            continue;
        }
        if let Some(bytes) = pin.slice(offset, clamped) {
            return PinProbe::Hit(bytes);
        }
    }
    PinProbe::Miss
}

pub fn inspect_slot_at(slot: &FileSlot, offset: u64) -> DataInspectorSnapshot {
    let file_size = slot.file_size();
    if file_size == 0 || offset >= file_size {
        return DataInspectorSnapshot::empty(offset, file_size);
    }

    let need = file_size
        .saturating_sub(offset)
        .min(INSPECTOR_WINDOW_BYTES as u64) as usize;
    let mut buf = [0u8; INSPECTOR_WINDOW_BYTES];

    if slot.backing_kind() == BackingKind::HeapSnapshot {
        return read_via_handle(slot, offset, file_size, need, false);
    }

    match probe_verified_fresh_pin(slot, offset, need) {
        PinProbe::Hit(pinned) => {
            let count = pinned.len().min(need);
            buf[..count].copy_from_slice(&pinned[..count]);
            return snapshot_from_buf(offset, file_size, buf, count, false);
        }
        PinProbe::StaleOnDisk => {
            return read_via_handle(slot, offset, file_size, need, true);
        }
        PinProbe::Miss => {}
    }

    if let Some(count) = try_read_fresh_pread_viewport(slot, offset, need, &mut buf) {
        return snapshot_from_buf(offset, file_size, buf, count, false);
    }

    read_via_handle(slot, offset, file_size, need, true)
}

#[inline]
const fn snapshot_from_buf(
    offset: u64,
    file_size: u64,
    bytes: [u8; INSPECTOR_WINDOW_BYTES],
    len: usize,
    read_error: bool,
) -> DataInspectorSnapshot {
    DataInspectorSnapshot {
        offset,
        file_size,
        bytes,
        len: len as u8,
        read_error,
        peer_diff: None,
    }
}

fn try_read_fresh_pread_viewport(
    slot: &FileSlot,
    offset: u64,
    need: usize,
    buf: &mut [u8; INSPECTOR_WINDOW_BYTES],
) -> Option<usize> {
    if slot.backing_kind() != BackingKind::PagedPread
        || slot.stale
        || slot.view.needs_viewport_resync()
    {
        return None;
    }
    if let Some(backing) = slot.view.backing() {
        match backing.probe_disk_fingerprint() {
            Ok(Some(disk_fp)) if disk_fp == *backing.live_fingerprint() => {}
            Ok(None) => {}
            _ => return None,
        }
    }
    let view_start = slot.view.viewport_start_offset();
    if offset < view_start {
        return None;
    }
    let rel = usize::try_from(offset - view_start).ok()?;
    let vp = slot.view.active_bytes();
    let end = rel.checked_add(need)?;
    if end > vp.len() {
        return None;
    }
    buf[..need].copy_from_slice(&vp[rel..end]);
    Some(need)
}

fn read_via_handle(
    slot: &FileSlot,
    offset: u64,
    file_size: u64,
    need: usize,
    guarded: bool,
) -> DataInspectorSnapshot {
    let mut buf = [0u8; INSPECTOR_WINDOW_BYTES];
    let handle = slot.read_handle();
    let res = if guarded {
        handle.read_at_guarded(offset, &mut buf[..need])
    } else {
        handle.read_at(offset, &mut buf[..need])
    };
    match res {
        Ok(n) => snapshot_from_buf(offset, file_size, buf, n.min(need), false),
        Err(_) => snapshot_from_buf(offset, file_size, buf, 0, true),
    }
}

#[inline]
const fn range_contains(start: u64, len: u64, offset: u64) -> Option<u64> {
    if offset < start {
        return None;
    }
    let delta = offset - start;
    if delta < len {
        Some(delta)
    } else {
        None
    }
}

fn find_run_on_side(diffs: &[DiffRun], offset: u64, side_a: bool) -> Option<&DiffRun> {
    let idx = diffs.partition_point(|r| {
        let start = if side_a { r.offset_a } else { r.offset_b };
        start <= offset
    });
    if idx == 0 {
        return None;
    }
    let candidate = &diffs[idx - 1];
    let start = if side_a {
        candidate.offset_a
    } else {
        candidate.offset_b
    };
    range_contains(start, candidate.len, offset).map(|_| candidate)
}

fn build_peer_diff_from_run(
    engine: &FileEngine,
    focus_slot: SlotId,
    peer_slot: SlotId,
    run: &DiffRun,
    offset: u64,
    focus_is_a: bool,
) -> Option<PeerDiffInfo> {
    let (focus_start, peer_start, peer_preview) = if focus_is_a {
        (run.offset_a, run.offset_b, run.preview_b.as_slice())
    } else {
        (run.offset_b, run.offset_a, run.preview_a.as_slice())
    };
    let delta = range_contains(focus_start, run.len, offset)?;
    let peer_offset = peer_start.checked_add(delta)?;
    let peer_byte = usize::try_from(delta)
        .ok()
        .and_then(|d| peer_preview.get(d).copied())
        .or_else(|| read_single_peer_byte(engine, peer_slot, peer_offset));

    Some(PeerDiffInfo {
        focus_slot,
        peer_slot,
        peer_offset: Some(peer_offset),
        peer_byte,
        is_tail: false,
    })
}

fn read_single_peer_byte(engine: &FileEngine, peer_slot: SlotId, peer_offset: u64) -> Option<u8> {
    let slot = engine.slots.resolve_target(Some(peer_slot)).ok()?;
    let mut one = [0u8; 1];
    match slot.read_handle().read_at_guarded(peer_offset, &mut one) {
        Ok(1) => Some(one[0]),
        _ => None,
    }
}

/// Resolves optional peer-slot byte context at `offset` in `O(log N)` time, handling
/// cross-slot diffs, same-slot diffs (`slot_a == slot_b`), overlapping runs, and tails.
pub fn resolve_peer_diff(
    engine: &FileEngine,
    cs: &CompareState,
    focus_slot: SlotId,
    offset: u64,
) -> Option<PeerDiffInfo> {
    let is_a = focus_slot == cs.slot_a;
    let is_b = focus_slot == cs.slot_b;
    if !is_a && !is_b {
        return None;
    }
    let slot_a_fresh = engine
        .slots
        .resolve_target(Some(cs.slot_a))
        .is_ok_and(|s| !s.stale);
    let slot_b_fresh = engine
        .slots
        .resolve_target(Some(cs.slot_b))
        .is_ok_and(|s| !s.stale);
    if !slot_a_fresh || !slot_b_fresh {
        return None;
    }

    if let Some(active_run) = cs.active_diff_index.and_then(|i| cs.diffs.get(i)) {
        if is_a {
            if let Some(info) =
                build_peer_diff_from_run(engine, focus_slot, cs.slot_b, active_run, offset, true)
            {
                return Some(info);
            }
        }
        if is_b {
            if let Some(info) =
                build_peer_diff_from_run(engine, focus_slot, cs.slot_a, active_run, offset, false)
            {
                return Some(info);
            }
        }
    }

    if is_a {
        if let Some(run) = find_run_on_side(&cs.diffs, offset, true) {
            return build_peer_diff_from_run(engine, focus_slot, cs.slot_b, run, offset, true);
        }
    }
    if is_b {
        if let Some(run) = find_run_on_side(&cs.diffs, offset, false) {
            return build_peer_diff_from_run(engine, focus_slot, cs.slot_a, run, offset, false);
        }
    }

    resolve_peer_tail(cs, focus_slot, offset, is_a, is_b)
}

fn resolve_peer_tail(
    cs: &CompareState,
    focus_slot: SlotId,
    offset: u64,
    is_a: bool,
    is_b: bool,
) -> Option<PeerDiffInfo> {
    if !cs.done {
        return None;
    }
    if is_a && cs.tail_a_bytes > 0 && range_contains(cs.tail_a_start, cs.tail_a_bytes, offset).is_some()
    {
        return Some(PeerDiffInfo {
            focus_slot,
            peer_slot: cs.slot_b,
            peer_offset: None,
            peer_byte: None,
            is_tail: true,
        });
    }
    if is_b && cs.tail_b_bytes > 0 && range_contains(cs.tail_b_start, cs.tail_b_bytes, offset).is_some()
    {
        return Some(PeerDiffInfo {
            focus_slot,
            peer_slot: cs.slot_a,
            peer_offset: None,
            peer_byte: None,
            is_tail: true,
        });
    }
    None
}

#[inline]
const fn is_explicit_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn classify_ascii_control(ch: char) -> &'static str {
    match ch {
        '\0' => "NUL",
        '\t' => "TAB",
        '\n' => "LF",
        '\r' => "CR",
        '\x1b' => "ESC",
        '\x7f' => "DEL",
        _ => "CTRL",
    }
}

/// Formats a [`Utf8Inspection`] into `out` with zero heap allocations and full terminal
/// safety (never emits raw C0/C1 controls, Bidi overrides, soft hyphens, BOM, or Unicode tags).
pub fn write_utf8_safe(
    out: &mut impl fmt::Write,
    insp: Utf8Inspection,
    wide: bool,
) -> fmt::Result {
    match insp {
        Utf8Inspection::Empty => out.write_str("—"),
        Utf8Inspection::Invalid {
            lead_byte,
            truncated_at_eof: true,
        } => write!(out, "trunc 0x{:02X}", lead_byte),
        Utf8Inspection::Invalid {
            lead_byte,
            truncated_at_eof: false,
        } => write!(out, "inv 0x{:02X}", lead_byte),
        Utf8Inspection::Valid { ch, byte_len } => write_valid_utf8_char(out, ch, byte_len, wide),
    }
}

fn write_valid_utf8_char(
    out: &mut impl fmt::Write,
    ch: char,
    byte_len: u8,
    wide: bool,
) -> fmt::Result {
    let cp = ch as u32;
    if ch.is_control() {
        out.write_str(classify_ascii_control(ch))?;
    } else if is_explicit_bidi_control(ch) {
        out.write_str("BIDI")?;
    } else if is_bidi_or_zero_width(ch) {
        out.write_str("FMT")?;
    } else if ch == ' ' {
        out.write_str("' '")?;
    } else if ch.is_whitespace() {
        out.write_str("WS")?;
    } else if ch == '\u{FFFD}' {
        out.write_str("REPL")?;
    } else if matches!(
        UnicodeWidthChar::width(ch),
        Some(UNICODE_WIDTH_SINGLE) | Some(UNICODE_WIDTH_DOUBLE)
    ) {
        write!(out, "'{}'", ch)?;
    } else {
        out.write_str("ZW")?;
    }

    if wide {
        write!(out, " (U+{:04X}, {}B)", cp, byte_len)
    } else {
        write!(out, " U+{:04X}", cp)
    }
}

/// Stack-backed `fmt::Write` buffer for zero-allocation float formatting.
struct StackTextBuf {
    buf: [u8; FLOAT_STACK_CAP],
    len: usize,
}

impl StackTextBuf {
    const fn new() -> Self {
        Self {
            buf: [0u8; FLOAT_STACK_CAP],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for StackTextBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let rem = self.buf.len().saturating_sub(self.len);
        let take = bytes.len().min(rem);
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
        Ok(())
    }
}

fn write_trimmed_fixed(out: &mut impl fmt::Write, raw: &str) -> fmt::Result {
    let Some((int_part, frac_part)) = raw.split_once('.') else {
        return out.write_str(raw);
    };
    let trimmed = frac_part.trim_end_matches('0');
    out.write_str(int_part)?;
    out.write_char('.')?;
    if trimmed.is_empty() {
        out.write_char('0')
    } else {
        out.write_str(trimmed)
    }
}

fn write_trimmed_scientific(out: &mut impl fmt::Write, raw: &str) -> fmt::Result {
    let Some((mantissa, exp)) = raw.split_once('e') else {
        return out.write_str(raw);
    };
    if let Some((int_part, frac_part)) = mantissa.split_once('.') {
        let trimmed = frac_part.trim_end_matches('0');
        out.write_str(int_part)?;
        if !trimmed.is_empty() {
            out.write_char('.')?;
            out.write_str(trimmed)?;
        }
    } else {
        out.write_str(mantissa)?;
    }
    out.write_char('e')?;
    out.write_str(exp)
}

fn write_float_value(out: &mut impl fmt::Write, val: f64, wide: bool) -> fmt::Result {
    if val.is_nan() {
        return out.write_str(if val.is_sign_negative() { "-NaN" } else { "NaN" });
    }
    if val.is_infinite() {
        return out.write_str(if val.is_sign_negative() { "-inf" } else { "+inf" });
    }
    if val == 0.0 {
        return out.write_str(if val.is_sign_negative() { "-0.0" } else { "0.0" });
    }
    let abs = val.abs();
    let mut tmp = StackTextBuf::new();
    if abs < FLOAT_SCI_MIN || abs >= FLOAT_SCI_MAX {
        let prec = if wide {
            FLOAT_PREC_WIDE
        } else {
            FLOAT_PREC_STANDARD
        };
        let _ = write!(tmp, "{:.prec$e}", val, prec = prec);
        write_trimmed_scientific(out, tmp.as_str())
    } else {
        let prec = if wide {
            FLOAT_FIXED_PREC_WIDE
        } else {
            FLOAT_FIXED_PREC_STANDARD
        };
        let _ = write!(tmp, "{:.prec$}", val, prec = prec);
        write_trimmed_fixed(out, tmp.as_str())
    }
}

/// Formats an IEEE-754 `f32` into `out` with zero heap allocations and bounded width.
pub fn write_f32(out: &mut impl fmt::Write, val: f32, wide: bool) -> fmt::Result {
    write_float_value(out, f64::from(val), wide)
}

/// Formats an IEEE-754 `f64` into `out` with zero heap allocations and bounded width.
pub fn write_f64(out: &mut impl fmt::Write, val: f64, wide: bool) -> fmt::Result {
    write_float_value(out, val, wide)
}

impl FileEngine {
    pub(crate) fn install_compare_result(
        &mut self,
        slot_a: SlotId,
        slot_b: SlotId,
        pre_size_a: u64,
        pre_size_b: u64,
        result: &StreamDiffResult,
    ) {
        let span_a = result.bytes_compared.saturating_add(result.remaining_len_a);
        let tail_a_start = result
            .start_offset_a
            .saturating_add(span_a.saturating_sub(result.tail_a_bytes));
        let span_b = result.bytes_compared.saturating_add(result.remaining_len_b);
        let tail_b_start = result
            .start_offset_b
            .saturating_add(span_b.saturating_sub(result.tail_b_bytes));
        let reserve_hint = result.diffs.len().saturating_mul(2).saturating_add(2);
        if self.diff_highlight_scratch.capacity() < reserve_hint {
            self.diff_highlight_scratch
                .reserve(reserve_hint.saturating_sub(self.diff_highlight_scratch.len()));
        }
        self.compare_state = Some(CompareState {
            slot_a,
            slot_b,
            diffs: result.diffs.clone(),
            active_diff_index: (!result.diffs.is_empty()).then_some(0),
            next_offset_a: result.next_offset_a,
            next_offset_b: result.next_offset_b,
            remaining_len_a: result.remaining_len_a,
            remaining_len_b: result.remaining_len_b,
            tail_a_start,
            tail_b_start,
            tail_a_bytes: result.tail_a_bytes,
            tail_b_bytes: result.tail_b_bytes,
            done: result.done,
            equal: result.equal,
        });
        if result.file_size_a != pre_size_a {
            if let Ok(slot) = self.slots.resolve_target_mut(Some(slot_a)) {
                let _ = slot.check_freshness();
            }
        }
        if result.file_size_b != pre_size_b {
            if let Ok(slot) = self.slots.resolve_target_mut(Some(slot_b)) {
                let _ = slot.check_freshness();
            }
        }
        self.invalidate_stale_compare_state();
        self.is_dirty = true;
    }
}

impl FileEngine {
    /// Clears active comparison state and resets inline diff highlights on all slot transformers.
    pub fn clear_compare_state(&mut self) {
        self.compare_state = None;
        self.diff_highlight_scratch.clear();
        self.transformer.set_diff_highlights(&[]);
        for slot in &mut self.slots.slots {
            if let Some(t) = slot.transformer.as_deref_mut() {
                t.set_diff_highlights(&[]);
            }
        }
        self.is_dirty = true;
    }

    pub(crate) fn compute_visible_resync_start(
        &self,
        current_start: u64,
        cols: usize,
        rows: usize,
        desired_size: usize,
    ) -> u64 {
        if cols == 0 || rows == 0 || desired_size == 0 {
            return current_start;
        }
        let current_end = current_start.saturating_add(desired_size as u64);
        if self.cursor_offset >= current_start && self.cursor_offset < current_end {
            if self.view_mode == crate::config::ViewMode::PlainText {
                if let Some(slot) = self.slots.focus_slot_ref() {
                    let bytes = slot.active_viewport_bytes();
                    return plain_text_visible_resync_start(
                        bytes,
                        current_start,
                        self.cursor_offset,
                        cols,
                        rows,
                    );
                }
            }
            return current_start;
        }
        let row_start = self.transformer.align_to_row_start(self.cursor_offset, cols);
        let back_bytes = rows.saturating_sub(1).saturating_mul(cols) as u64;
        row_start.saturating_sub(back_bytes)
    }

    pub(crate) fn sync_diff_highlights_for_viewport(&mut self, view_start: u64, bytes_len: usize) {
        self.diff_highlight_scratch.clear();
        if let (Some(fid), Some(cs)) = (self.slots.focus_id(), self.compare_state.as_ref()) {
            let view_end = view_start.saturating_add(bytes_len as u64);
            project_compare_highlights_for_viewport(
                fid,
                cs,
                view_start,
                view_end,
                &mut self.diff_highlight_scratch,
            );
        }
        self.transformer
            .set_diff_highlights(&self.diff_highlight_scratch);
    }
}

#[inline]
fn push_clipped_diff_range(
    out: &mut Vec<DiffHighlightRange>,
    start: u64,
    len: u64,
    active: bool,
    view_start: u64,
    view_end: u64,
) {
    if len == 0 || view_start >= view_end {
        return;
    }
    let end = start.saturating_add(len);
    let clipped_start = start.max(view_start);
    let clipped_end = end.min(view_end);
    if clipped_start < clipped_end {
        out.push(DiffHighlightRange {
            start: clipped_start,
            end: clipped_end,
            active,
        });
    }
}

fn plain_text_visible_resync_start(
    bytes: &[u8],
    current_start: u64,
    cursor_offset: u64,
    cols: usize,
    rows: usize,
) -> u64 {
    let Some(rel_cursor) = usize::try_from(cursor_offset.saturating_sub(current_start)).ok() else {
        return current_start;
    };
    if rel_cursor >= bytes.len() || cols == 0 || rows == 0 {
        return current_start;
    }
    let prefix = &bytes[..=rel_cursor];
    let total_rows = count_plain_text_visual_rows(prefix, cols);
    if total_rows <= rows {
        return current_start;
    }
    let skip_rows = total_rows - rows;
    let skip_bytes = advance_plain_text_visual_rows(prefix, cols, skip_rows);
    current_start.saturating_add(skip_bytes as u64)
}

fn count_plain_text_visual_rows(slice: &[u8], cols: usize) -> usize {
    let mut rows = 1usize;
    let mut col = 0usize;
    let mut idx = 0usize;
    while idx < slice.len() {
        if slice[idx] == b'\n' {
            if idx + 1 < slice.len() {
                rows += 1;
            }
            col = 0;
            idx += 1;
            continue;
        }
        col += 1;
        if col >= cols && idx + 1 < slice.len() {
            rows += 1;
            col = 0;
        }
        idx += 1;
    }
    rows
}

fn advance_plain_text_visual_rows(slice: &[u8], cols: usize, skip_rows: usize) -> usize {
    let mut skipped = 0usize;
    let mut col = 0usize;
    let mut idx = 0usize;
    while idx < slice.len() && skipped < skip_rows {
        if slice[idx] == b'\n' {
            skipped += 1;
            col = 0;
            idx += 1;
            continue;
        }
        col += 1;
        idx += 1;
        if col >= cols {
            skipped += 1;
            col = 0;
        }
    }
    idx
}

fn project_side_runs(
    cs: &CompareState,
    side_a: bool,
    view_start: u64,
    view_end: u64,
    out: &mut Vec<DiffHighlightRange>,
) {
    let start_idx = cs.diffs.partition_point(|run| {
        let off = if side_a { run.offset_a } else { run.offset_b };
        off.saturating_add(run.len) <= view_start
    });
    for (idx, run) in cs.diffs.iter().enumerate().skip(start_idx) {
        let off = if side_a { run.offset_a } else { run.offset_b };
        if off >= view_end {
            break;
        }
        let active = cs.active_diff_index == Some(idx);
        push_clipped_diff_range(out, off, run.len, active, view_start, view_end);
    }
}

fn project_compare_highlights_for_viewport(
    focus_id: SlotId,
    cs: &CompareState,
    view_start: u64,
    view_end: u64,
    out: &mut Vec<DiffHighlightRange>,
) {
    let is_a = focus_id == cs.slot_a;
    let is_b = focus_id == cs.slot_b;
    if (!is_a && !is_b) || view_start >= view_end {
        return;
    }
    if is_a {
        project_side_runs(cs, true, view_start, view_end, out);
    }
    if is_b {
        project_side_runs(cs, false, view_start, view_end, out);
    }
    if cs.done {
        if is_a && cs.tail_a_bytes > 0 {
            push_clipped_diff_range(out, cs.tail_a_start, cs.tail_a_bytes, false, view_start, view_end);
        }
        if is_b && cs.tail_b_bytes > 0 {
            push_clipped_diff_range(out, cs.tail_b_start, cs.tail_b_bytes, false, view_start, view_end);
        }
    }
}
