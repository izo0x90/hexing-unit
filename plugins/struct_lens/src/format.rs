//! Scalar decoding, enum/bitflags/display formatting (`unix_ts`, `ipv4`, `ipv6`, `f32`/`f64`,
//! `ascii`/`utf8`/`utf16`), bounded hex previews, and `expect` assertion verification.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

use hexing_plugin_sdk::text::sanitize_single_line_text;

use crate::schema::{
    BaseType, DisplayFormat, Endian, FieldSpec, MAX_EXPECT_HEX_BYTES, MAX_RAW_HEX_PREVIEW_BYTES,
    MAX_VALUE_DISPLAY_CHARS, StructSchema, parse_hex_bytes, parse_int_lit_str,
};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const HEX_HI_SHIFT: u8 = 4;
const HEX_NIBBLE_MASK: u8 = 0x0F;
const HEX_CHARS_PER_BYTE: usize = 3;
const ASCII_PRINTABLE_MIN: u8 = 0x20;
const ASCII_PRINTABLE_MAX: u8 = 0x7E;
const IPV4_LEN: usize = 4;
const IPV6_LEN: usize = 16;
const U32_BYTES: usize = 4;
const U64_BYTES: usize = 8;
const U64_BITS: u8 = 64;
const ELLIPSIS_EXTRA_BYTES: usize = 4;
const LEAP_CYCLE_4: i128 = 4;
const LEAP_CYCLE_100: i128 = 100;
const FLOAT_SCI_HI: f64 = 1e12;
const FLOAT_SCI_LO: f64 = 1e-4;

// Howard Hinnant civil-from-days constants (exact Gregorian calendar in i128, years 0000..=9999).
const SECS_PER_DAY: i128 = 86_400;
const SECS_PER_HOUR: i128 = 3_600;
const SECS_PER_MIN: i128 = 60;
const UNIX_TS_MIN_SECS: i128 = -62_167_219_200; // 0000-01-01T00:00:00Z
const UNIX_TS_MAX_SECS: i128 = 253_402_300_799; // 9999-12-31T23:59:59Z
const HINNANT_EPOCH_SHIFT: i128 = 719_468;
const DAYS_PER_ERA: i128 = 146_097;
const ERA_MINUS_ONE: i128 = 146_096;
const YEARS_PER_ERA: i128 = 400;
const DAYS_PER_4Y: i128 = 1_460;
const DAYS_PER_100Y: i128 = 36_524;
const DAYS_PER_YEAR: i128 = 365;
const MARCH_MONTH_MULT: i128 = 5;
const MARCH_MONTH_OFF: i128 = 2;
const MARCH_MONTH_DIV: i128 = 153;
const MONTHS_BEFORE_MARCH: i128 = 10;
const MONTH_SHIFT_MAR: i128 = 3;
const MONTH_SHIFT_JAN: i128 = 9;
const MARCH_DAY_DIV: i128 = 5;

/// Closed status taxonomy shared across `eval.rs`, `view.rs`, and Pure-TOON responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldStatus {
    Ok,
    Mismatch,
    Truncated,
    Capped,
    Unterminated,
    Oob,
    Error,
}

impl FieldStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Mismatch => "mismatch",
            Self::Truncated => "truncated",
            Self::Capped => "capped",
            Self::Unterminated => "unterminated",
            Self::Oob => "oob",
            Self::Error => "error",
        }
    }
}

/// Decodes a bounded hex preview (max `MAX_RAW_HEX_PREVIEW_BYTES` bytes) with `... (+NB)` suffix.
pub fn format_hex_preview(raw: &[u8], declared_len: usize) -> String {
    let show = raw.len().min(MAX_RAW_HEX_PREVIEW_BYTES);
    let mut s = String::with_capacity(show.saturating_mul(HEX_CHARS_PER_BYTE).saturating_add(16));
    for (idx, &b) in raw[..show].iter().enumerate() {
        if idx > 0 {
            s.push(' ');
        }
        s.push(HEX_DIGITS[(b >> HEX_HI_SHIFT) as usize] as char);
        s.push(HEX_DIGITS[(b & HEX_NIBBLE_MASK) as usize] as char);
    }
    let omitted = declared_len.saturating_sub(show);
    if omitted > 0 {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&format!("... (+{}B)", omitted));
    }
    s
}

/// Formats printable ASCII preview for tail bytes.
pub fn format_tail_ascii(raw: &[u8]) -> String {
    let show = raw.len().min(MAX_RAW_HEX_PREVIEW_BYTES);
    let mut out = String::with_capacity(show);
    for &b in &raw[..show] {
        if (ASCII_PRINTABLE_MIN..=ASCII_PRINTABLE_MAX).contains(&b) {
            out.push(b as char);
        } else {
            out.push('.');
        }
    }
    out
}

/// Sanitizes and bounds a single-line display string to `MAX_VALUE_DISPLAY_CHARS` chars.
pub fn clamp_display_text(raw: &str) -> String {
    let clean = sanitize_single_line_text(raw);
    let mut chars = clean.chars();
    let mut out = String::with_capacity(clean.len().min(MAX_VALUE_DISPLAY_CHARS + ELLIPSIS_EXTRA_BYTES));
    for _ in 0..MAX_VALUE_DISPLAY_CHARS {
        let Some(c) = chars.next() else {
            return out;
        };
        out.push(c);
    }
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

/// Decodes an integer scalar from `raw` (`raw.len() == bits / 8`).
pub fn decode_int(raw: &[u8], ty: BaseType, endian: Endian) -> Option<i128> {
    let le = endian == Endian::Le;
    match ty {
        BaseType::U8 => raw.first().map(|&b| i128::from(b)),
        BaseType::I8 => raw.first().map(|&b| i128::from(b as i8)),
        BaseType::U16 => {
            let a: [u8; 2] = raw.try_into().ok()?;
            Some(i128::from(if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }))
        }
        BaseType::I16 => {
            let a: [u8; 2] = raw.try_into().ok()?;
            Some(i128::from(if le { i16::from_le_bytes(a) } else { i16::from_be_bytes(a) }))
        }
        BaseType::U32 => {
            let a: [u8; U32_BYTES] = raw.try_into().ok()?;
            Some(i128::from(if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }))
        }
        BaseType::I32 => {
            let a: [u8; U32_BYTES] = raw.try_into().ok()?;
            Some(i128::from(if le { i32::from_le_bytes(a) } else { i32::from_be_bytes(a) }))
        }
        BaseType::U64 => {
            let a: [u8; U64_BYTES] = raw.try_into().ok()?;
            Some(i128::from(if le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }))
        }
        BaseType::I64 => {
            let a: [u8; U64_BYTES] = raw.try_into().ok()?;
            Some(i128::from(if le { i64::from_le_bytes(a) } else { i64::from_be_bytes(a) }))
        }
        _ => None,
    }
}

/// Formats an integer with optional enum, bitflags, or display mode.
pub fn format_int_value(
    val: i128,
    ty: BaseType,
    field: &FieldSpec,
    schema: &StructSchema,
) -> String {
    if let Some(tbl) = resolve_enum_table(field, schema) {
        return format_with_enum(val, ty, field.display, tbl);
    }
    if let Some(tbl) = resolve_flags_table(field, schema)
        && let Ok(uval) = u64::try_from(val)
    {
        return format_with_bitflags(uval, ty, tbl);
    }
    format_int_display(val, ty, field.display)
}

fn resolve_enum_table<'a>(
    field: &'a FieldSpec,
    schema: &'a StructSchema,
) -> Option<&'a BTreeMap<String, String>> {
    if let Some(inline) = &field.enum_values {
        return Some(inline);
    }
    field.enum_ref.as_deref().and_then(|k| schema.enums.get(k))
}

fn resolve_flags_table<'a>(
    field: &'a FieldSpec,
    schema: &'a StructSchema,
) -> Option<&'a BTreeMap<String, String>> {
    if let Some(inline) = &field.flag_bits {
        return Some(inline);
    }
    field.flags_ref.as_deref().and_then(|k| schema.bitflags.get(k))
}

fn format_with_enum(val: i128, ty: BaseType, display: DisplayFormat, tbl: &BTreeMap<String, String>) -> String {
    let base = match display {
        DisplayFormat::Hex | DisplayFormat::Bin | DisplayFormat::Oct => format_int_display(val, ty, display),
        _ => val.to_string(),
    };
    for (k, label) in tbl {
        if parse_int_lit_str(k).ok() == Some(val) {
            return clamp_display_text(&format!("{} ({})", base, label));
        }
    }
    clamp_display_text(&format!("{} (UNKNOWN)", base))
}

fn format_with_bitflags(val: u64, ty: BaseType, tbl: &BTreeMap<String, String>) -> String {
    let width_hex = match ty.int_bits().unwrap_or(U64_BITS) {
        8 => format!("0x{:02x}", val),
        16 => format!("0x{:04x}", val),
        32 => format!("0x{:08x}", val),
        _ => format!("0x{:x}", val),
    };
    if val == 0 {
        return format!("{} (NONE)", width_hex);
    }
    let mut parsed: BTreeMap<u64, &str> = BTreeMap::new();
    for (k, label) in tbl {
        if let Ok(n) = parse_int_lit_str(k)
            && let Ok(mask) = u64::try_from(n)
            && mask != 0
        {
            parsed.insert(mask, label.as_str());
        }
    }
    let mut names = Vec::new();
    let mut matched = 0u64;
    for (mask, label) in parsed {
        if (val & mask) == mask {
            names.push(label.to_string());
            matched |= mask;
        }
    }
    let unknown = val & !matched;
    if unknown != 0 {
        names.push(format!("0x{:x}", unknown));
    }
    clamp_display_text(&format!("{} ({})", width_hex, names.join(" | ")))
}

fn format_int_hex(val: i128) -> String {
    if val < 0 {
        format!("-0x{:x}", val.unsigned_abs())
    } else {
        format!("0x{:x}", val as u128)
    }
}

fn format_int_display(val: i128, ty: BaseType, display: DisplayFormat) -> String {
    match display {
        DisplayFormat::Auto | DisplayFormat::Dec => val.to_string(),
        DisplayFormat::Hex => format_int_hex(val),
        DisplayFormat::Bin => {
            if val < 0 {
                format!("-0b{:b}", val.unsigned_abs())
            } else {
                format!("0b{:b}", val as u128)
            }
        }
        DisplayFormat::Oct => {
            if val < 0 {
                format!("-0o{:o}", val.unsigned_abs())
            } else {
                format!("0o{:o}", val as u128)
            }
        }
        DisplayFormat::Ipv4 => {
            if ty == BaseType::U32
                && let Ok(u) = u32::try_from(val)
            {
                Ipv4Addr::from(u).to_string()
            } else {
                val.to_string()
            }
        }
        DisplayFormat::UnixTs => format_unix_ts(val),
        DisplayFormat::Ascii => {
            if let Ok(b) = u8::try_from(val)
                && (ASCII_PRINTABLE_MIN..=ASCII_PRINTABLE_MAX).contains(&b)
            {
                format!("'{}' (0x{:02x})", b as char, b)
            } else {
                format_int_hex(val)
            }
        }
        DisplayFormat::Ipv6 => val.to_string(),
    }
}

/// Formats a Unix timestamp in seconds as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`) using `i128`
/// Euclidean division (safe for pre-1970, `i64::MIN`, and `u64::MAX`).
pub fn format_unix_ts(secs: i128) -> String {
    if !(UNIX_TS_MIN_SECS..=UNIX_TS_MAX_SECS).contains(&secs) {
        return format!("{} (out-of-range unix_ts)", secs);
    }
    let days = secs.div_euclid(SECS_PER_DAY);
    let rem = secs.rem_euclid(SECS_PER_DAY);
    let hour = rem / SECS_PER_HOUR;
    let min = (rem % SECS_PER_HOUR) / SECS_PER_MIN;
    let sec = rem % SECS_PER_MIN;

    let z = days + HINNANT_EPOCH_SHIFT;
    let era = if z >= 0 { z } else { z - ERA_MINUS_ONE } / DAYS_PER_ERA;
    let doe = z - era * DAYS_PER_ERA;
    let yoe = (doe - doe / DAYS_PER_4Y + doe / DAYS_PER_100Y - doe / ERA_MINUS_ONE) / DAYS_PER_YEAR;
    let mut year = yoe + era * YEARS_PER_ERA;
    let doy = doe - (DAYS_PER_YEAR * yoe + yoe / LEAP_CYCLE_4 - yoe / LEAP_CYCLE_100);
    let mp = (MARCH_MONTH_MULT * doy + MARCH_MONTH_OFF) / MARCH_MONTH_DIV;
    let day = doy - (MARCH_MONTH_DIV * mp + MARCH_MONTH_OFF) / MARCH_DAY_DIV + 1;
    let month = if mp < MONTHS_BEFORE_MARCH {
        mp + MONTH_SHIFT_MAR
    } else {
        mp - MONTH_SHIFT_JAN
    };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, min, sec
    )
}

/// Formats an `f32` safely without JSON NaN/Inf hazards or 300-char decimal explosions.
pub fn format_f32(raw: &[u8], endian: Endian) -> Option<String> {
    let a: [u8; U32_BYTES] = raw.try_into().ok()?;
    let bits = if endian == Endian::Le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) };
    let v = f32::from_bits(bits);
    Some(if v.is_nan() {
        format!("NaN (0x{:08x})", bits)
    } else if v.is_infinite() {
        if v.is_sign_positive() { "Infinity".to_string() } else { "-Infinity".to_string() }
    } else if v != 0.0 && (f64::from(v.abs()) >= FLOAT_SCI_HI || f64::from(v.abs()) < FLOAT_SCI_LO) {
        format!("{:e}", v)
    } else {
        format!("{}", v)
    })
}

/// Formats an `f64` safely without JSON NaN/Inf hazards or 309-char decimal explosions.
pub fn format_f64(raw: &[u8], endian: Endian) -> Option<String> {
    let a: [u8; U64_BYTES] = raw.try_into().ok()?;
    let bits = if endian == Endian::Le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) };
    let v = f64::from_bits(bits);
    Some(if v.is_nan() {
        format!("NaN (0x{:016x})", bits)
    } else if v.is_infinite() {
        if v.is_sign_positive() { "Infinity".to_string() } else { "-Infinity".to_string() }
    } else if v != 0.0 && (v.abs() >= FLOAT_SCI_HI || v.abs() < FLOAT_SCI_LO) {
        format!("{:e}", v)
    } else {
        format!("{}", v)
    })
}

/// Formats raw byte fields (`ipv4`, `ipv6`, `ascii`, or bounded hex summary).
pub fn format_bytes_value(raw: &[u8], declared_len: usize, display: DisplayFormat, trim_nul: bool) -> String {
    if display == DisplayFormat::Ipv4
        && let Ok(arr) = <[u8; IPV4_LEN]>::try_from(raw)
    {
        return Ipv4Addr::from(arr).to_string();
    }
    if display == DisplayFormat::Ipv6
        && let Ok(arr) = <[u8; IPV6_LEN]>::try_from(raw)
    {
        return Ipv6Addr::from(arr).to_string();
    }
    if display == DisplayFormat::Ascii {
        return format_ascii_str(raw, trim_nul);
    }
    if declared_len == 0 {
        return "[] (0B)".to_string();
    }
    format!("[{}B] {}", declared_len, format_hex_preview(raw, declared_len))
}

/// Decodes ASCII bytes (replacing bytes >= 0x80 and controls with `.`, optional trailing NUL trim).
pub fn format_ascii_str(raw: &[u8], trim_nul: bool) -> String {
    let slice = if trim_nul { strip_trailing_nul(raw) } else { raw };
    let mut s = String::with_capacity(slice.len().min(MAX_VALUE_DISPLAY_CHARS + ELLIPSIS_EXTRA_BYTES));
    for &b in slice {
        if b < 0x80 {
            s.push(b as char);
        } else {
            s.push('.');
        }
    }
    clamp_display_text(&s)
}

/// Decodes UTF-8 bytes lossily with optional trailing NUL trim and terminal sanitization.
pub fn format_utf8_str(raw: &[u8], trim_nul: bool) -> String {
    let slice = if trim_nul { strip_trailing_nul(raw) } else { raw };
    let lossy = String::from_utf8_lossy(slice);
    clamp_display_text(&lossy)
}

/// Decodes UTF-16LE/BE code units lossily without display sanitization (for exact `expect`).
pub fn decode_utf16_raw(raw: &[u8], le: bool, trim_nul: bool) -> String {
    let (chunks, rem) = raw.as_chunks::<2>();
    let mut units: Vec<u16> = chunks
        .iter()
        .map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) })
        .collect();
    if trim_nul {
        while units.last() == Some(&0) {
            units.pop();
        }
    }
    let mut decoded = String::from_utf16_lossy(&units);
    if !rem.is_empty() {
        decoded.push('\u{FFFD}');
    }
    decoded
}

/// Decodes UTF-16LE/BE code units lossily with optional trailing NUL trim and sanitization.
pub fn format_utf16_str(raw: &[u8], le: bool, trim_nul: bool) -> String {
    clamp_display_text(&decode_utf16_raw(raw, le, trim_nul))
}

fn strip_trailing_nul(raw: &[u8]) -> &[u8] {
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == 0 {
        end -= 1;
    }
    &raw[..end]
}

/// Checks an integer `expect` assertion.
pub fn verify_expect_int(actual: i128, expect: &str) -> (FieldStatus, String) {
    match parse_int_lit_str(expect) {
        Ok(expected) if expected == actual => (FieldStatus::Ok, String::new()),
        Ok(expected) => (
            FieldStatus::Mismatch,
            clamp_display_text(&format!("expected {}, got {}", expected, actual)),
        ),
        Err(e) => (FieldStatus::Error, clamp_display_text(&format!("invalid expect: {}", e))),
    }
}

/// Checks a raw byte `expect` assertion against hex bytes.
pub fn verify_expect_bytes(actual: &[u8], expect: &str) -> (FieldStatus, String) {
    match parse_hex_bytes(expect, MAX_EXPECT_HEX_BYTES) {
        Ok(expected) if expected.as_slice() == actual => (FieldStatus::Ok, String::new()),
        Ok(expected) => (
            FieldStatus::Mismatch,
            clamp_display_text(&format!(
                "expected [{}], got [{}]",
                format_hex_preview(&expected, expected.len()),
                format_hex_preview(actual, actual.len())
            )),
        ),
        Err(e) => (FieldStatus::Error, clamp_display_text(&format!("invalid expect: {}", e))),
    }
}

/// Checks an exact decoded string `expect` assertion.
pub fn verify_expect_str(actual: &str, expect: &str) -> (FieldStatus, String) {
    if actual == expect {
        (FieldStatus::Ok, String::new())
    } else {
        (
            FieldStatus::Mismatch,
            clamp_display_text(&format!("expected '{}', got '{}'", expect, actual)),
        )
    }
}
