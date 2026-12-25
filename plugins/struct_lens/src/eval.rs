//! Bounded, panic-free declarative binary struct evaluator with lexical scoping, dynamic
//! endianness, conditional fields, pointer jumps, decoupled preview caps, and tail previews.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::eval_strings::{eval_counted_bytes_field, eval_cstr_field, eval_utf16_field};
use crate::format::{
    FieldStatus, clamp_display_text, decode_int, format_f32, format_f64, format_hex_preview,
    format_int_value, format_tail_ascii, verify_expect_int, verify_expect_str,
};
use crate::schema::{
    BaseType, ConditionOp, ConditionValue, Endian, EndianSwitch, FieldSpec, MAX_ARRAY_ELEMENTS,
    MAX_EVAL_DEPTH, MAX_EVAL_ROWS, MAX_EVAL_STEPS, MAX_SLICE_BYTES, MAX_TOTAL_DECODED_BYTES,
    OffsetBase, OffsetSpec, StructSchema, WhenSpec,
};

const BITS_PER_BYTE: usize = 8;
const F32_BYTES: usize = 4;
const F64_BYTES: usize = 8;
const U64_BITS: u8 = 64;

/// Single decoded field row (used directly by both Pure-TOON MCP/CLI and TUI viewport).
#[derive(Debug, Clone)]
pub struct EvaluatedField {
    pub path: String,
    pub start_off: u64,
    pub end_off: u64,
    pub size: usize,
    pub field_type: String,
    pub raw_hex: String,
    pub value: String,
    pub status: FieldStatus,
    pub note: String,
}

/// Flat Pure-TOON serializable field DTO (always emits all 8 keys for tabular compression).
#[derive(Debug, Clone, Serialize)]
pub struct FieldDto {
    pub path: String,
    pub offset: String,
    pub size: usize,
    pub field_type: String,
    pub raw_hex: String,
    pub value: String,
    pub status: &'static str,
    pub note: String,
}

impl EvaluatedField {
    pub fn to_dto(&self) -> FieldDto {
        FieldDto {
            path: self.path.clone(),
            offset: format!("0x{:x}", self.start_off),
            size: self.size,
            field_type: self.field_type.clone(),
            raw_hex: self.raw_hex.clone(),
            value: self.value.clone(),
            status: self.status.as_str(),
            note: self.note.clone(),
        }
    }
}

/// Complete struct evaluation output including blind-tail preview fields for agent iteration.
#[derive(Debug, Clone)]
pub struct EvalOutput {
    pub schema_name: String,
    pub endian: Endian,
    pub slice_offset: u64,
    pub bytes_available: usize,
    pub bytes_consumed: usize,
    pub bytes_remaining: usize,
    pub next_offset: u64,
    pub tail_preview_hex: String,
    pub tail_preview_ascii: String,
    pub valid_assertions: usize,
    pub failed_assertions: usize,
    pub parse_errors: usize,
    pub truncated: bool,
    pub warning: Option<String>,
    pub fields: Vec<EvaluatedField>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScopedInt {
    pub(crate) val: i128,
    pub(crate) bits: u8,
}

impl ScopedInt {
    fn masked_u64(self) -> u64 {
        if self.bits >= U64_BITS {
            self.val as u64
        } else {
            let mask = (1u64 << self.bits) - 1;
            (self.val as u64) & mask
        }
    }
}

enum OffsetErr {
    Unresolved(String),
    Oob(String),
}

pub(crate) struct EvalCtx<'a> {
    pub(crate) schema: &'a StructSchema,
    pub(crate) bytes: &'a [u8],
    pub(crate) slice_offset: u64,
    pub(crate) effective_endian: Endian,
    pub(crate) cursor: usize,
    pub(crate) high_water: usize,
    pub(crate) max_rows: usize,
    pub(crate) steps: usize,
    pub(crate) total_decoded: usize,
    pub(crate) valid_assertions: usize,
    pub(crate) failed_assertions: usize,
    pub(crate) parse_errors: usize,
    pub(crate) row_cap_hit: bool,
    pub(crate) budget_exhausted: bool,
    pub(crate) truncated: bool,
    pub(crate) warning: Option<String>,
    pub(crate) scope: Vec<BTreeMap<String, ScopedInt>>,
    pub(crate) rows: Vec<EvaluatedField>,
}

impl<'a> EvalCtx<'a> {
    pub(crate) fn push_warn(&mut self, msg: &str) {
        match &mut self.warning {
            Some(existing) if !existing.contains(msg) => {
                existing.push_str("; ");
                existing.push_str(msg);
            }
            Some(_) => {}
            None => self.warning = Some(msg.to_string()),
        }
    }

    pub(crate) fn should_halt(&self) -> bool {
        self.row_cap_hit || self.budget_exhausted || self.steps > MAX_EVAL_STEPS
    }

    fn bump_step(&mut self) -> bool {
        self.steps = self.steps.saturating_add(1);
        if self.steps > MAX_EVAL_STEPS {
            self.truncated = true;
            self.push_warn("evaluation step budget (4096) exhausted");
            return false;
        }
        true
    }

    pub(crate) fn can_emit_row(&mut self) -> bool {
        if self.rows.len() >= self.max_rows {
            self.row_cap_hit = true;
            self.truncated = true;
            self.push_warn(&format!("output capped at {} rows", self.max_rows));
            return false;
        }
        true
    }

    pub(crate) fn lookup_int(&self, name: &str) -> Option<ScopedInt> {
        for frame in self.scope.iter().rev() {
            if let Some(&v) = frame.get(name) {
                return Some(v);
            }
        }
        None
    }

    fn bind_int(&mut self, name: &str, val: i128, bits: u8) {
        if let Some(frame) = self.scope.last_mut() {
            frame.insert(name.to_string(), ScopedInt { val, bits });
        }
    }

    pub(crate) fn account_decoded(&mut self, len: usize) -> bool {
        self.total_decoded = self.total_decoded.saturating_add(len);
        if self.total_decoded > MAX_TOTAL_DECODED_BYTES {
            self.budget_exhausted = true;
            self.truncated = true;
            self.push_warn("cumulative decoded byte budget (2 MiB) exhausted");
            return false;
        }
        true
    }

    pub(crate) fn advance_high_water(&mut self, end_local: usize) {
        self.high_water = self.high_water.max(end_local.min(self.bytes.len()));
    }

    pub(crate) fn record_expect_status(&mut self, status: FieldStatus) {
        match status {
            FieldStatus::Ok => self.valid_assertions += 1,
            FieldStatus::Mismatch => self.failed_assertions += 1,
            FieldStatus::Error => self.parse_errors += 1,
            _ => {}
        }
    }

    pub(crate) fn emit_error_row(&mut self, path: &str, start: usize, ty: &str, reason: String) {
        self.parse_errors += 1;
        self.push_row(
            path.to_string(),
            start,
            0,
            ty,
            String::new(),
            String::new(),
            FieldStatus::Error,
            reason,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_row(
        &mut self,
        path: String,
        local_start: usize,
        size: usize,
        field_type: &str,
        raw_hex: String,
        value: String,
        status: FieldStatus,
        note: String,
    ) {
        let start_off = self.slice_offset.saturating_add(local_start as u64);
        let end_off = start_off.saturating_add(size as u64);
        self.rows.push(EvaluatedField {
            path: clamp_display_text(&path),
            start_off,
            end_off,
            size,
            field_type: clamp_display_text(field_type),
            raw_hex,
            value: clamp_display_text(&value),
            status,
            note: clamp_display_text(&note),
        });
    }
}

/// Evaluates `schema` over `bytes` starting at `slice_offset` with optional top-level `endian_override`.
pub fn evaluate_schema(
    schema: &StructSchema,
    bytes: &[u8],
    slice_offset: u64,
    endian_override: Option<Endian>,
    max_rows: usize,
) -> EvalOutput {
    let capped_len = bytes.len().min(MAX_SLICE_BYTES);
    let work = &bytes[..capped_len];
    let default_endian = endian_override.unwrap_or(schema.endian);
    let mut ctx = EvalCtx {
        schema,
        bytes: work,
        slice_offset,
        effective_endian: default_endian,
        cursor: 0,
        high_water: 0,
        max_rows: max_rows.clamp(1, MAX_EVAL_ROWS),
        steps: 0,
        total_decoded: 0,
        valid_assertions: 0,
        failed_assertions: 0,
        parse_errors: 0,
        row_cap_hit: false,
        budget_exhausted: false,
        truncated: bytes.len() > MAX_SLICE_BYTES,
        warning: None,
        scope: vec![BTreeMap::new()],
        rows: Vec::new(),
    };
    if bytes.len() > MAX_SLICE_BYTES {
        ctx.push_warn("input slice clamped at 16 MiB");
    }

    eval_field_list(&mut ctx, &schema.fields, "", 0, default_endian, 0);

    let consumed = ctx.high_water.min(work.len());
    let tail = &work[consumed..];
    EvalOutput {
        schema_name: clamp_display_text(&schema.name),
        endian: ctx.effective_endian,
        slice_offset,
        bytes_available: work.len(),
        bytes_consumed: consumed,
        bytes_remaining: work.len().saturating_sub(consumed),
        next_offset: slice_offset.saturating_add(consumed as u64),
        tail_preview_hex: if tail.is_empty() {
            String::new()
        } else {
            format_hex_preview(tail, tail.len())
        },
        tail_preview_ascii: format_tail_ascii(tail),
        valid_assertions: ctx.valid_assertions,
        failed_assertions: ctx.failed_assertions,
        parse_errors: ctx.parse_errors,
        truncated: ctx.truncated,
        warning: ctx.warning,
        fields: ctx.rows,
    }
}

fn eval_field_list(
    ctx: &mut EvalCtx<'_>,
    fields: &[FieldSpec],
    prefix: &str,
    struct_start: usize,
    endian: Endian,
    depth: usize,
) {
    if depth > MAX_EVAL_DEPTH {
        ctx.truncated = true;
        ctx.push_warn("maximum struct nesting depth (16) reached");
        return;
    }
    for field in fields {
        if ctx.should_halt() || !ctx.bump_step() {
            break;
        }
        let path = if prefix.is_empty() {
            field.name.clone()
        } else {
            format!("{}.{}", prefix, field.name)
        };
        eval_single_field(ctx, field, &path, struct_start, endian, depth);
    }
}

fn eval_when(ctx: &EvalCtx<'_>, when: &WhenSpec) -> bool {
    let Some(scoped) = ctx.lookup_int(&when.field) else {
        return false;
    };
    match (when.op, &when.value) {
        (ConditionOp::Eq, ConditionValue::Single(v)) => scoped.val == v.0,
        (ConditionOp::Ne, ConditionValue::Single(v)) => scoped.val != v.0,
        (ConditionOp::Gt, ConditionValue::Single(v)) => scoped.val > v.0,
        (ConditionOp::Ge, ConditionValue::Single(v)) => scoped.val >= v.0,
        (ConditionOp::Lt, ConditionValue::Single(v)) => scoped.val < v.0,
        (ConditionOp::Le, ConditionValue::Single(v)) => scoped.val <= v.0,
        (ConditionOp::BitSet, ConditionValue::Single(v)) => {
            u64::try_from(v.0).is_ok_and(|m| m != 0 && (scoped.masked_u64() & m) == m)
        }
        (ConditionOp::BitClear, ConditionValue::Single(v)) => {
            u64::try_from(v.0).is_ok_and(|m| m != 0 && (scoped.masked_u64() & m) == 0)
        }
        (ConditionOp::In, ConditionValue::List(list)) => list.iter().any(|item| item.0 == scoped.val),
        _ => false,
    }
}

fn resolve_offset_jump(
    ctx: &EvalCtx<'_>,
    spec: &OffsetSpec,
    struct_start: usize,
) -> Result<usize, OffsetErr> {
    let target_i128: i128 = match spec {
        OffsetSpec::Absolute(abs) => i128::from(struct_start as u64) + i128::from(*abs),
        OffsetSpec::Relative(delta) => i128::from(ctx.cursor as u64) + i128::from(*delta),
        OffsetSpec::FromField(ff) => {
            let scoped = ctx.lookup_int(&ff.from_field).ok_or_else(|| {
                OffsetErr::Unresolved(format!("unresolved offset field '{}'", ff.from_field))
            })?;
            let base = match ff.base {
                OffsetBase::SliceStart => 0i128,
                OffsetBase::StructStart => i128::from(struct_start as u64),
                OffsetBase::Here => i128::from(ctx.cursor as u64),
            };
            base.checked_add(scoped.val)
                .and_then(|v| v.checked_add(i128::from(ff.add)))
                .ok_or_else(|| OffsetErr::Oob("offset arithmetic overflow".to_string()))?
        }
    };
    if target_i128 < 0 || target_i128 > ctx.bytes.len() as i128 {
        return Err(OffsetErr::Oob(format!(
            "target offset {} outside slice [0..={}]",
            target_i128,
            ctx.bytes.len()
        )));
    }
    usize::try_from(target_i128)
        .map_err(|_| OffsetErr::Oob("target offset out of usize range".to_string()))
}

fn apply_field_offset(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    struct_start: usize,
    saved_cursor: usize,
) -> bool {
    let Some(off_spec) = &field.offset else {
        return true;
    };
    match resolve_offset_jump(ctx, off_spec, struct_start) {
        Ok(target) => {
            ctx.cursor = target;
            true
        }
        Err(err) => {
            if ctx.can_emit_row() {
                ctx.parse_errors += 1;
                let (status, reason) = match err {
                    OffsetErr::Unresolved(r) => (FieldStatus::Error, r),
                    OffsetErr::Oob(r) => (FieldStatus::Oob, r),
                };
                ctx.push_row(
                    path.to_string(),
                    saved_cursor,
                    0,
                    &field.field_type,
                    String::new(),
                    String::new(),
                    status,
                    reason,
                );
            }
            false
        }
    }
}

fn apply_endian_switch(
    ctx: &mut EvalCtx<'_>,
    sw: &EndianSwitch,
    fallback: Endian,
    depth: usize,
) -> Endian {
    let Some(scoped) = ctx.lookup_int(&sw.field) else {
        ctx.parse_errors += 1;
        ctx.push_warn(&format!("unresolved endian_switch field '{}'", sw.field));
        return fallback;
    };
    let switched = if scoped.val == sw.le.0 {
        Endian::Le
    } else if scoped.val == sw.be.0 {
        Endian::Be
    } else {
        ctx.push_warn(&format!(
            "endian_switch field '{}' has unexpected value {}; using {}",
            sw.field,
            scoped.val,
            fallback.as_str()
        ));
        return fallback;
    };
    if depth == 0 {
        ctx.effective_endian = switched;
    }
    switched
}

fn eval_single_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    struct_start: usize,
    inherited_endian: Endian,
    depth: usize,
) {
    if let Some(when) = &field.when
        && !eval_when(ctx, when)
    {
        return;
    }
    let saved_cursor = ctx.cursor;
    if !apply_field_offset(ctx, field, path, struct_start, saved_cursor) {
        return;
    }
    let Some((ty, suffix_endian)) = BaseType::parse_with_endian(&field.field_type) else {
        ctx.parse_errors += 1;
        if field.restore_cursor {
            ctx.cursor = saved_cursor;
        }
        return;
    };
    let mut eff_endian = suffix_endian.or(field.endian).unwrap_or(inherited_endian);
    if let Some(sw) = &field.endian_switch {
        eff_endian = apply_endian_switch(ctx, sw, eff_endian, depth);
    }

    match ty {
        BaseType::U8
        | BaseType::I8
        | BaseType::U16
        | BaseType::I16
        | BaseType::U32
        | BaseType::I32
        | BaseType::U64
        | BaseType::I64 => eval_int_field(ctx, field, ty, path, eff_endian),
        BaseType::F32 | BaseType::F64 => eval_float_field(ctx, field, ty, path, eff_endian),
        BaseType::Bytes | BaseType::Ascii | BaseType::Utf8 | BaseType::Padding => {
            eval_counted_bytes_field(ctx, field, ty, path)
        }
        BaseType::Cstr => eval_cstr_field(ctx, field, path),
        BaseType::Utf16Le | BaseType::Utf16Be => eval_utf16_field(ctx, field, ty, path),
        BaseType::Struct => eval_struct_field(ctx, field, path, eff_endian, depth),
        BaseType::Array => eval_array_field(ctx, field, path, struct_start, eff_endian, depth),
    }

    if field.restore_cursor {
        ctx.cursor = saved_cursor;
    }
}

fn eval_int_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    ty: BaseType,
    path: &str,
    endian: Endian,
) {
    if !ctx.can_emit_row() {
        return;
    }
    let bits = ty.int_bits().unwrap_or(BITS_PER_BYTE as u8);
    let byte_len = usize::from(bits) / BITS_PER_BYTE;
    let start = ctx.cursor;
    let Some(end) = start.checked_add(byte_len) else {
        emit_truncated(ctx, path, start, 0, &field.field_type, "offset overflow");
        return;
    };
    if end > ctx.bytes.len() {
        let avail = ctx.bytes.len().saturating_sub(start);
        emit_truncated(
            ctx,
            path,
            start,
            avail,
            &field.field_type,
            &format!("need {}B, only {}B available", byte_len, avail),
        );
        ctx.cursor = ctx.bytes.len();
        return;
    }
    if !ctx.account_decoded(byte_len) {
        return;
    }
    let raw = &ctx.bytes[start..end];
    ctx.cursor = end;
    ctx.advance_high_water(end);

    let Some(val) = decode_int(raw, ty, endian) else {
        return;
    };
    let (status, note) = match &field.expect {
        Some(exp) => {
            let (st, n) = verify_expect_int(val, exp);
            ctx.record_expect_status(st);
            (st, n)
        }
        None => (FieldStatus::Ok, String::new()),
    };
    if !field.name.is_empty() {
        ctx.bind_int(&field.name, val, bits);
    }
    let formatted = format_int_value(val, ty, field, ctx.schema);
    ctx.push_row(
        path.to_string(),
        start,
        byte_len,
        &field.field_type,
        format_hex_preview(raw, byte_len),
        formatted,
        status,
        note,
    );
}

fn eval_float_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    ty: BaseType,
    path: &str,
    endian: Endian,
) {
    if !ctx.can_emit_row() {
        return;
    }
    let byte_len = if ty == BaseType::F32 { F32_BYTES } else { F64_BYTES };
    let start = ctx.cursor;
    let Some(end) = start.checked_add(byte_len) else {
        emit_truncated(ctx, path, start, 0, &field.field_type, "offset overflow");
        return;
    };
    if end > ctx.bytes.len() {
        let avail = ctx.bytes.len().saturating_sub(start);
        emit_truncated(
            ctx,
            path,
            start,
            avail,
            &field.field_type,
            &format!("need {}B, only {}B available", byte_len, avail),
        );
        ctx.cursor = ctx.bytes.len();
        return;
    }
    if !ctx.account_decoded(byte_len) {
        return;
    }
    let raw = &ctx.bytes[start..end];
    ctx.cursor = end;
    ctx.advance_high_water(end);
    let formatted = if ty == BaseType::F32 {
        format_f32(raw, endian).unwrap_or_default()
    } else {
        format_f64(raw, endian).unwrap_or_default()
    };
    let (status, note) = check_str_expect(ctx, &formatted, field.expect.as_deref());
    ctx.push_row(
        path.to_string(),
        start,
        byte_len,
        &field.field_type,
        format_hex_preview(raw, byte_len),
        formatted,
        status,
        note,
    );
}

pub(crate) fn resolve_dynamic_count(ctx: &EvalCtx<'_>, field: &FieldSpec) -> Result<usize, String> {
    if let Some(c) = field.count {
        return Ok(c);
    }
    let Some(cf) = &field.count_field else {
        return Err("missing count or count_field".to_string());
    };
    let scoped = ctx
        .lookup_int(cf)
        .ok_or_else(|| format!("unresolved count_field '{}'", cf))?;
    if scoped.val < 0 {
        return Err(format!("negative count_field '{}' ({})", cf, scoped.val));
    }
    usize::try_from(scoped.val).map_err(|_| format!("count_field '{}' overflows usize", cf))
}

fn eval_struct_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    endian: Endian,
    depth: usize,
) {
    let sub_fields: Option<&[FieldSpec]> = match (&field.struct_ref, &field.fields) {
        (Some(sr), _) => ctx.schema.structs.get(sr).map(Vec::as_slice),
        (None, Some(inline)) => Some(inline.as_slice()),
        _ => None,
    };
    let Some(sub) = sub_fields else {
        ctx.parse_errors += 1;
        return;
    };
    let sub_start = ctx.cursor;
    ctx.scope.push(BTreeMap::new());
    eval_field_list(ctx, sub, path, sub_start, endian, depth + 1);
    ctx.scope.pop();
}

fn eval_array_field(
    ctx: &mut EvalCtx<'_>,
    field: &FieldSpec,
    path: &str,
    struct_start: usize,
    endian: Endian,
    depth: usize,
) {
    if depth >= MAX_EVAL_DEPTH {
        ctx.truncated = true;
        ctx.push_warn("maximum nesting depth (16) reached inside array");
        return;
    }
    let Some(max_iters) = resolve_array_max_iters(ctx, field, path) else {
        return;
    };
    let direct_struct = if field.element.is_none() {
        field
            .struct_ref
            .as_deref()
            .and_then(|sr| ctx.schema.structs.get(sr).map(Vec::as_slice))
    } else {
        None
    };
    let elem_spec = build_array_element_spec(field);
    let sequential_no_offset = direct_struct.is_some() || elem_spec.offset.is_none();

    let mut iters_done = 0usize;
    for idx in 0..max_iters {
        if ctx.should_halt() || !ctx.bump_step() {
            break;
        }
        if ctx.cursor >= ctx.bytes.len() {
            if field.repeat_until_eof {
                break;
            }
            if sequential_no_offset && idx > 0 {
                ctx.truncated = true;
                ctx.push_warn(&format!(
                    "array '{}' truncated at EOF after {}/{} elements",
                    path, idx, max_iters
                ));
                break;
            }
        }
        iters_done += 1;
        let iter_start = ctx.cursor;
        let elem_path = format!("{}[{}]", path, idx);
        ctx.scope.push(BTreeMap::new());
        if let Some(sub) = direct_struct {
            eval_field_list(ctx, sub, &elem_path, iter_start, endian, depth + 1);
        } else {
            eval_single_field(ctx, &elem_spec, &elem_path, struct_start, endian, depth + 1);
        }
        ctx.scope.pop();
        if field.repeat_until_eof && ctx.cursor <= iter_start && !ctx.should_halt() {
            ctx.push_warn("zero-length array element stopped repeat_until_eof");
            break;
        }
    }
    if field.repeat_until_eof && ctx.cursor < ctx.bytes.len() && iters_done == MAX_ARRAY_ELEMENTS {
        ctx.truncated = true;
        ctx.push_warn("repeat_until_eof capped at 256 elements");
    }
}

fn resolve_array_max_iters(ctx: &mut EvalCtx<'_>, field: &FieldSpec, path: &str) -> Option<usize> {
    if field.repeat_until_eof {
        return Some(MAX_ARRAY_ELEMENTS);
    }
    match resolve_dynamic_count(ctx, field) {
        Ok(c) => {
            if c > MAX_ARRAY_ELEMENTS {
                ctx.truncated = true;
                ctx.push_warn("array iteration count capped at 256 elements");
            }
            Some(c.min(MAX_ARRAY_ELEMENTS))
        }
        Err(reason) => {
            if ctx.can_emit_row() {
                ctx.emit_error_row(path, ctx.cursor, &field.field_type, reason);
            }
            None
        }
    }
}

fn build_array_element_spec(field: &FieldSpec) -> FieldSpec {
    if let Some(elem) = &field.element {
        return (**elem).clone();
    }
    FieldSpec {
        field_type: field.element_type.clone().unwrap_or_default(),
        endian: None,
        display: field.display,
        enum_ref: field.enum_ref.clone(),
        enum_values: field.enum_values.clone(),
        flags_ref: field.flags_ref.clone(),
        flag_bits: field.flag_bits.clone(),
        expect: field.expect.clone(),
        ..FieldSpec::default()
    }
}

pub(crate) fn check_str_expect(
    ctx: &mut EvalCtx<'_>,
    actual: &str,
    expect: Option<&str>,
) -> (FieldStatus, String) {
    let Some(exp) = expect else {
        return (FieldStatus::Ok, String::new());
    };
    let (st, n) = verify_expect_str(actual, exp);
    ctx.record_expect_status(st);
    (st, n)
}

pub(crate) fn emit_truncated(
    ctx: &mut EvalCtx<'_>,
    path: &str,
    start: usize,
    avail: usize,
    ty: &str,
    note: &str,
) {
    ctx.truncated = true;
    ctx.parse_errors += 1;
    let raw = &ctx.bytes[start..start.saturating_add(avail).min(ctx.bytes.len())];
    ctx.push_row(
        path.to_string(),
        start,
        avail,
        ty,
        format_hex_preview(raw, avail),
        String::new(),
        FieldStatus::Truncated,
        note.to_string(),
    );
}
