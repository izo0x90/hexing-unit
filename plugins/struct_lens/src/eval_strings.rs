//! Counted bytes/padding, ASCII/UTF-8, C-string, and UTF-16LE/BE field evaluators
//! unified over `EvalCtx::read_window` (`ByteSource`-capable).

use crate::eval::{EvalCtx, check_str_expect, emit_truncated, resolve_dynamic_count};
use crate::format::{
    FieldStatus, clamp_display_text, decode_utf16_raw, format_ascii_str, format_bytes_value,
    format_hex_preview, format_utf8_str, verify_expect_bytes,
};
use crate::schema::{
    BaseType, DEFAULT_CSTR_LEN, DEFAULT_UTF16_CSTR_UNITS, FieldSpec, MAX_BYTES_FIELD_LEN,
    MAX_CSTR_LEN, MAX_EXPECT_HEX_BYTES, MAX_UTF16_CSTR_UNITS, MAX_UTF16_UNITS, parse_hex_bytes,
};

const UTF16_UNIT_BYTES: usize = 2;

pub(crate) fn eval_counted_bytes_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    ty: BaseType,
    path: &str,
) {
    if !ctx.can_emit_row() {
        return;
    }
    let start = ctx.cursor;
    let declared = match resolve_dynamic_count(ctx, field) {
        Ok(c) => c,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let avail_u64 = ctx.avail_from(start);
    let declared_u64 = declared as u64;
    let truncated_tail = declared_u64 > avail_u64;
    let actual_span = usize::try_from(declared_u64.min(avail_u64)).unwrap_or(usize::MAX);
    let end = start.saturating_add(actual_span as u64);

    if ty == BaseType::Padding {
        ctx.cursor = end;
        if !truncated_tail {
            ctx.advance_high_water(start, end);
        }
        emit_padding_row(ctx, field, path, start, actual_span, declared, avail_u64, truncated_tail);
        return;
    }

    let capped = actual_span > MAX_BYTES_FIELD_LEN;
    let inspect_len = actual_span.min(MAX_BYTES_FIELD_LEN);
    if !ctx.account_decoded(inspect_len) {
        return;
    }
    let window = match ctx.read_window(start, inspect_len) {
        Ok(buf) => buf,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let slice = window.as_ref();
    ctx.cursor = end;
    if !truncated_tail {
        ctx.advance_high_water(start, end);
    }
    emit_counted_data_row(ctx, field, ty, path, start, slice, actual_span, declared, avail_u64, capped, truncated_tail);
}

#[allow(clippy::too_many_arguments)]
fn emit_counted_data_row(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    ty: BaseType,
    path: &str,
    start: u64,
    slice: &[u8],
    actual_span: usize,
    declared: usize,
    avail_u64: u64,
    capped: bool,
    truncated_tail: bool,
) {
    let value = match ty {
        BaseType::Bytes => format_bytes_value(slice, actual_span, field.display, field.trim_nul),
        BaseType::Ascii => format_ascii_str(slice, field.trim_nul),
        BaseType::Utf8 => format_utf8_str(slice, field.trim_nul),
        _ => String::new(),
    };
    let (status, note) =
        finalize_bytes_status(ctx, ty, slice, declared, avail_u64, capped, truncated_tail, field);
    ctx.push_row(
        path.to_string(),
        start,
        actual_span,
        &field.field_type,
        format_hex_preview(slice, actual_span),
        value,
        status,
        note,
    );
}

#[allow(clippy::too_many_arguments)]
fn finalize_bytes_status(
    ctx: &mut EvalCtx<'_>,
    ty: BaseType,
    slice: &[u8],
    declared: usize,
    avail: u64,
    capped: bool,
    truncated_tail: bool,
    field: &FieldSpec,
) -> (FieldStatus, String) {
    if truncated_tail {
        ctx.truncated = true;
        ctx.parse_errors += 1;
        return (
            FieldStatus::Truncated,
            format!("declared {}B, only {}B available", declared, avail),
        );
    }
    if capped {
        return finalize_capped_bytes(ctx, ty, declared, field.expect.as_deref());
    }
    if let Some(exp) = field.expect.as_deref() {
        return verify_bytes_or_str_expect(ctx, ty, slice, field.trim_nul, exp);
    }
    (FieldStatus::Ok, String::new())
}

fn finalize_capped_bytes(
    ctx: &mut EvalCtx<'_>,
    ty: BaseType,
    declared: usize,
    expect: Option<&str>,
) -> (FieldStatus, String) {
    ctx.push_warn("large bytes/string field preview capped; cursor advanced cleanly");
    let Some(exp) = expect else {
        return (
            FieldStatus::Capped,
            format!("preview capped at {}B; skipped {}B", MAX_BYTES_FIELD_LEN, declared),
        );
    };
    if ty == BaseType::Bytes
        && let Ok(expected) = parse_hex_bytes(exp, MAX_EXPECT_HEX_BYTES)
        && expected.len() != declared
    {
        ctx.failed_assertions += 1;
        return (
            FieldStatus::Mismatch,
            format!("expected {}B, got {}B (preview capped)", expected.len(), declared),
        );
    }
    (
        FieldStatus::Capped,
        format!(
            "preview capped at {}B; skipped {}B; expect skipped due to preview cap",
            MAX_BYTES_FIELD_LEN, declared
        ),
    )
}

fn verify_bytes_or_str_expect(
    ctx: &mut EvalCtx<'_>,
    ty: BaseType,
    slice: &[u8],
    trim_nul: bool,
    exp: &str,
) -> (FieldStatus, String) {
    if ty == BaseType::Bytes {
        let (st, n) = verify_expect_bytes(slice, exp);
        ctx.record_expect_status(st);
        return (st, n);
    }
    let effective = if trim_nul {
        let mut end = slice.len();
        while end > 0 && slice[end - 1] == 0 {
            end -= 1;
        }
        &slice[..end]
    } else {
        slice
    };
    if ty == BaseType::Ascii && !effective.is_ascii() {
        ctx.failed_assertions += 1;
        return (
            FieldStatus::Mismatch,
            format!("expected ASCII '{}', got non-ASCII bytes", exp),
        );
    }
    let decoded = String::from_utf8_lossy(effective);
    check_str_expect(ctx, decoded.as_ref(), Some(exp))
}

#[allow(clippy::too_many_arguments)]
fn emit_padding_row(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    start: u64,
    actual_span: usize,
    declared: usize,
    avail: u64,
    truncated_tail: bool,
) {
    let status = if truncated_tail { FieldStatus::Truncated } else { FieldStatus::Ok };
    let note = if truncated_tail {
        ctx.truncated = true;
        ctx.parse_errors += 1;
        format!("declared {}B padding, only {}B available", declared, avail)
    } else {
        String::new()
    };
    ctx.push_row(
        path.to_string(),
        start,
        actual_span,
        &field.field_type,
        String::new(),
        format!("<skip {}B>", actual_span),
        status,
        note,
    );
}

pub(crate) fn eval_cstr_field(ctx: &mut EvalCtx<'_>, field: &FieldSpec, path: &str) {
    if !ctx.can_emit_row() {
        return;
    }
    let start = ctx.cursor;
    let max_scan = field.max_len.unwrap_or(DEFAULT_CSTR_LEN).clamp(1, MAX_CSTR_LEN);
    let avail_u64 = ctx.avail_from(start);
    let budget_cap = ctx.remaining_decode_budget().saturating_add(1);
    let scan_len = usize::try_from(avail_u64)
        .unwrap_or(max_scan)
        .min(max_scan)
        .min(budget_cap);
    let window_cow = match ctx.read_window(start, scan_len) {
        Ok(buf) => buf,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let window = window_cow.as_ref();
    let (str_bytes, consumed, terminated) = match window.iter().position(|&b| b == 0) {
        Some(pos) => (&window[..pos], pos + 1, true),
        None => (window, window.len(), false),
    };
    if !ctx.account_decoded(consumed) {
        return;
    }
    let end = start.saturating_add(consumed as u64);
    ctx.cursor = end;
    ctx.advance_high_water(start, end);
    let raw_val = String::from_utf8_lossy(str_bytes);
    let display_val = format_utf8_str(str_bytes, false);
    let (status, note) = if !terminated {
        (FieldStatus::Unterminated, format!("no NUL within {}B", window.len()))
    } else {
        check_str_expect(ctx, raw_val.as_ref(), field.expect.as_deref())
    };
    ctx.push_row(
        path.to_string(),
        start,
        consumed,
        &field.field_type,
        format_hex_preview(&window[..consumed], consumed),
        display_val,
        status,
        note,
    );
}

pub(crate) fn eval_utf16_field(ctx: &mut EvalCtx<'_>, field: &FieldSpec, ty: BaseType, path: &str) {
    if !ctx.can_emit_row() {
        return;
    }
    let start = ctx.cursor;
    let le = ty == BaseType::Utf16Le;
    let avail_u64 = ctx.avail_from(start);
    if field.null_terminated {
        eval_utf16_null_terminated(ctx, field, path, start, le, avail_u64);
        return;
    }
    let declared_units = match resolve_dynamic_count(ctx, field) {
        Ok(c) => c,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let Some(declared_bytes) = declared_units.checked_mul(UTF16_UNIT_BYTES) else {
        emit_truncated(ctx, path, start, 0, &field.field_type, "utf16 byte length overflow");
        return;
    };
    eval_utf16_counted_body(ctx, field, path, start, le, avail_u64, declared_units, declared_bytes);
}

#[allow(clippy::too_many_arguments)]
fn eval_utf16_counted_body(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    start: u64,
    le: bool,
    avail_u64: u64,
    declared_units: usize,
    declared_bytes: usize,
) {
    let capped = declared_units > MAX_UTF16_UNITS;
    let truncated_tail = (declared_bytes as u64) > avail_u64;
    let actual_span = usize::try_from((declared_bytes as u64).min(avail_u64)).unwrap_or(usize::MAX);
    let inspect_bytes = actual_span.min(MAX_UTF16_UNITS * UTF16_UNIT_BYTES);
    if !ctx.account_decoded(inspect_bytes) {
        return;
    }
    let window = match ctx.read_window(start, inspect_bytes) {
        Ok(buf) => buf,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let slice = window.as_ref();
    let end = start.saturating_add(actual_span as u64);
    ctx.cursor = end;
    if !truncated_tail {
        ctx.advance_high_water(start, end);
    }
    let raw_str = decode_utf16_raw(slice, le, field.trim_nul);
    let display_str = clamp_display_text(&raw_str);
    let (status, note) = if truncated_tail {
        ctx.truncated = true;
        ctx.parse_errors += 1;
        (
            FieldStatus::Truncated,
            format!(
                "declared {} UTF-16 units ({}B), only {}B available",
                declared_units, declared_bytes, avail_u64
            ),
        )
    } else if capped {
        ctx.push_warn("large utf16 field preview capped; cursor advanced cleanly");
        let suffix = if field.expect.is_some() {
            "; expect skipped due to preview cap"
        } else {
            ""
        };
        (
            FieldStatus::Capped,
            format!("utf16 preview capped at {} units{}", MAX_UTF16_UNITS, suffix),
        )
    } else {
        check_str_expect(ctx, &raw_str, field.expect.as_deref())
    };
    ctx.push_row(
        path.to_string(),
        start,
        actual_span,
        &field.field_type,
        format_hex_preview(slice, actual_span),
        display_str,
        status,
        note,
    );
}

fn eval_utf16_null_terminated(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    start: u64,
    le: bool,
    avail_u64: u64,
) {
    let max_units = field
        .max_len
        .unwrap_or(DEFAULT_UTF16_CSTR_UNITS)
        .clamp(1, MAX_UTF16_CSTR_UNITS);
    let max_bytes = max_units.saturating_mul(UTF16_UNIT_BYTES);
    let budget_cap = ctx.remaining_decode_budget().saturating_add(UTF16_UNIT_BYTES);
    let probe_len = usize::try_from(avail_u64)
        .unwrap_or(max_bytes)
        .min(max_bytes)
        .min(budget_cap);
    let window_cow = match ctx.read_window(start, probe_len) {
        Ok(buf) => buf,
        Err(reason) => {
            ctx.emit_error_row(path, start, &field.field_type, reason);
            return;
        }
    };
    let window = window_cow.as_ref();
    let scan_units = (window.len() / UTF16_UNIT_BYTES).min(max_units);
    let nul_pos = (0..scan_units).find(|&i| {
        let off = i * UTF16_UNIT_BYTES;
        window[off] == 0 && window[off + 1] == 0
    });
    let has_dangling_odd = nul_pos.is_none()
        && window.len() < max_bytes
        && !window.len().is_multiple_of(UTF16_UNIT_BYTES);
    let (text_len, consumed, terminated) = match nul_pos {
        Some(pos) => (pos * UTF16_UNIT_BYTES, (pos + 1) * UTF16_UNIT_BYTES, true),
        None if has_dangling_odd => (window.len(), window.len(), false),
        None => (scan_units * UTF16_UNIT_BYTES, scan_units * UTF16_UNIT_BYTES, false),
    };
    if !ctx.account_decoded(consumed) {
        return;
    }
    let end = start.saturating_add(consumed as u64);
    ctx.cursor = end;
    if !has_dangling_odd {
        ctx.advance_high_water(start, end);
    }
    emit_utf16_nul_row(
        ctx,
        field,
        path,
        start,
        window,
        text_len,
        consumed,
        le,
        has_dangling_odd,
        terminated,
        scan_units,
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_utf16_nul_row(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    start: u64,
    window: &[u8],
    text_len: usize,
    consumed: usize,
    le: bool,
    has_dangling_odd: bool,
    terminated: bool,
    scan_units: usize,
) {
    let raw_str = decode_utf16_raw(&window[..text_len], le, false);
    let display_str = clamp_display_text(&raw_str);
    let (status, note) = if has_dangling_odd {
        ctx.truncated = true;
        ctx.parse_errors += 1;
        (
            FieldStatus::Truncated,
            format!("no UTF-16 NUL and truncated odd trailing byte ({}B)", window.len()),
        )
    } else if !terminated {
        (FieldStatus::Unterminated, format!("no UTF-16 NUL within {} units", scan_units))
    } else {
        check_str_expect(ctx, &raw_str, field.expect.as_deref())
    };
    ctx.push_row(
        path.to_string(),
        start,
        consumed,
        &field.field_type,
        format_hex_preview(&window[..consumed], consumed),
        display_str,
        status,
        note,
    );
}
