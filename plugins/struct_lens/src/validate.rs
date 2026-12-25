//! Static schema validation with O(V + E) 3-color DFS cycle/depth analysis, bounded error/field
//! budgets, duplicate numeric key checks, attribute applicability, and lexical scope diagnostics.

use std::collections::{BTreeMap, BTreeSet};

use hexing_plugin_sdk::text::is_bidi_or_zero_width;

use crate::schema::{
    BaseType, ConditionOp, ConditionValue, DisplayFormat, FieldSpec, MAX_ARRAY_ELEMENTS,
    MAX_BYTES_FIELD_LEN, MAX_CSTR_LEN, MAX_EVAL_DEPTH, MAX_EXPECT_HEX_BYTES, MAX_SCHEMA_FIELDS,
    MAX_SCHEMA_NAMED_DEFS, MAX_SCOPE_HINT_NAMES, MAX_TABLE_ENTRIES, MAX_UTF16_CSTR_UNITS,
    MAX_UTF16_UNITS, MAX_VALIDATION_ERRORS, MAX_WHEN_IN_VALUES, OffsetSpec, StructSchema,
    parse_hex_bytes, parse_int_lit_str,
};

const MAX_IDENT_LEN: usize = 128;
const MAX_MAGIC_HEX_BYTES: usize = 64;
const IPV4_BYTES: usize = 4;
const IPV6_BYTES: usize = 16;
const U64_BITS: u8 = 64;

/// Summary returned by `validate_schema`.
#[derive(Debug, Clone)]
pub struct ValidationSummary {
    pub valid: bool,
    pub total_fields: usize,
    pub errors: Vec<String>,
}

struct ValState {
    errors: Vec<String>,
    total_fields: usize,
    field_cap_reported: bool,
    error_cap_reported: bool,
}

impl ValState {
    fn new() -> Self {
        Self {
            errors: Vec::new(),
            total_fields: 0,
            field_cap_reported: false,
            error_cap_reported: false,
        }
    }

    fn push_err(&mut self, msg: String) {
        if self.errors.len() < MAX_VALIDATION_ERRORS {
            self.errors.push(msg);
        } else if !self.error_cap_reported {
            self.error_cap_reported = true;
            if let Some(last) = self.errors.last_mut() {
                *last = format!(
                    "{} (additional validation errors truncated at {})",
                    last, MAX_VALIDATION_ERRORS
                );
            }
        }
    }

    fn is_saturated(&self) -> bool {
        self.errors.len() >= MAX_VALIDATION_ERRORS || self.field_cap_reported
    }

    fn count_field(&mut self) -> bool {
        self.total_fields = self.total_fields.saturating_add(1);
        if self.total_fields > MAX_SCHEMA_FIELDS {
            if !self.field_cap_reported {
                self.field_cap_reported = true;
                self.push_err(format!(
                    "total schema field definitions exceeds limit ({})",
                    MAX_SCHEMA_FIELDS
                ));
            }
            return false;
        }
        true
    }
}

/// Validates every structural, typing, scoping, and DoS invariant of `schema`.
pub fn validate_schema(schema: &StructSchema) -> ValidationSummary {
    let mut st = ValState::new();
    validate_ident(&schema.name, "schema.name", &mut st);
    if let Some(magic) = &schema.magic
        && let Err(e) = parse_hex_bytes(&magic.hex, MAX_MAGIC_HEX_BYTES)
    {
        st.push_err(format!("magic.hex: {}", e));
    }
    if schema.structs.len() > MAX_SCHEMA_NAMED_DEFS {
        st.push_err(format!(
            "structs count ({}) exceeds limit ({})",
            schema.structs.len(),
            MAX_SCHEMA_NAMED_DEFS
        ));
    }
    if schema.enums.len() > MAX_SCHEMA_NAMED_DEFS {
        st.push_err(format!(
            "enums count ({}) exceeds limit ({})",
            schema.enums.len(),
            MAX_SCHEMA_NAMED_DEFS
        ));
    }
    if schema.bitflags.len() > MAX_SCHEMA_NAMED_DEFS {
        st.push_err(format!(
            "bitflags count ({}) exceeds limit ({})",
            schema.bitflags.len(),
            MAX_SCHEMA_NAMED_DEFS
        ));
    }
    if schema.fields.is_empty() {
        st.push_err("schema.fields: must contain at least one field".to_string());
    }

    validate_named_tables(schema, &mut st);
    check_struct_graph_cycles_and_depth(schema, &mut st);

    let mut scope: Vec<BTreeMap<String, BaseType>> = Vec::new();
    validate_field_list(schema, &schema.fields, "fields", &mut scope, 0, &mut st);

    for (sname, sfields) in &schema.structs {
        if st.is_saturated() {
            break;
        }
        validate_ident(sname, &format!("structs.{}", sname), &mut st);
        if sfields.is_empty() {
            st.push_err(format!("structs.{}: must contain at least one field", sname));
        }
        let mut struct_scope: Vec<BTreeMap<String, BaseType>> = Vec::new();
        validate_field_list(
            schema,
            sfields,
            &format!("structs.{}", sname),
            &mut struct_scope,
            0,
            &mut st,
        );
    }

    ValidationSummary {
        valid: st.errors.is_empty(),
        total_fields: st.total_fields,
        errors: st.errors,
    }
}

fn validate_ident(ident: &str, ctx: &str, st: &mut ValState) {
    if ident.is_empty() {
        st.push_err(format!("{}: identifier cannot be empty", ctx));
        return;
    }
    if ident.len() > MAX_IDENT_LEN {
        st.push_err(format!("{}: identifier exceeds {} bytes", ctx, MAX_IDENT_LEN));
    }
    let bad = ident.chars().any(|c| {
        c.is_control()
            || is_bidi_or_zero_width(c)
            || c.is_whitespace()
            || matches!(c, '.' | '[' | ']')
    });
    if bad {
        st.push_err(format!(
            "{}: identifier '{}' contains forbidden characters (whitespace, control, '.', '[', or ']')",
            ctx, ident
        ));
    }
}

fn validate_named_tables(schema: &StructSchema, st: &mut ValState) {
    for (name, entries) in &schema.enums {
        if st.is_saturated() {
            break;
        }
        validate_ident(name, &format!("enums.{}", name), st);
        validate_int_map(entries, &format!("enums.{}", name), false, st);
    }
    for (name, entries) in &schema.bitflags {
        if st.is_saturated() {
            break;
        }
        validate_ident(name, &format!("bitflags.{}", name), st);
        validate_int_map(entries, &format!("bitflags.{}", name), true, st);
    }
}

fn validate_int_map(
    entries: &BTreeMap<String, String>,
    ctx: &str,
    positive_u64_mask: bool,
    st: &mut ValState,
) {
    if entries.is_empty() {
        st.push_err(format!("{}: table cannot be empty", ctx));
        return;
    }
    if entries.len() > MAX_TABLE_ENTRIES {
        st.push_err(format!(
            "{}: entry count ({}) exceeds limit ({})",
            ctx,
            entries.len(),
            MAX_TABLE_ENTRIES
        ));
        return;
    }
    let mut seen = BTreeSet::new();
    for (k, label) in entries {
        if label.trim().is_empty() {
            st.push_err(format!("{}: label for key '{}' cannot be empty", ctx, k));
        }
        match parse_int_lit_str(k) {
            Ok(v) => {
                if positive_u64_mask && (v <= 0 || v > u64::MAX as i128) {
                    st.push_err(format!("{}: bitflag mask '{}' must be a non-zero u64", ctx, k));
                }
                if !seen.insert(v) {
                    st.push_err(format!("{}: duplicate numeric key '{}' (value {})", ctx, k, v));
                }
            }
            Err(e) => st.push_err(format!("{}: key '{}': {}", ctx, k, e)),
        }
    }
}

// ---------- O(V + E) 3-color DFS Cycle & Memoized Depth Analysis ----------

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitColor {
    Visiting,
    Cycle,
    Done(usize),
}

fn collect_direct_refs_in_fields(
    fields: &[FieldSpec],
    out: &mut Vec<(String, usize)>,
    extra_depth: usize,
) -> usize {
    if extra_depth > MAX_EVAL_DEPTH {
        return extra_depth;
    }
    let mut max_inline = extra_depth;
    for f in fields {
        let Some((ty, _)) = BaseType::parse_with_endian(&f.field_type) else {
            continue;
        };
        if ty == BaseType::Struct {
            if let Some(r) = &f.struct_ref {
                out.push((r.clone(), extra_depth + 1));
            }
            if let Some(inline) = &f.fields {
                let d = collect_direct_refs_in_fields(inline, out, extra_depth + 1);
                max_inline = max_inline.max(d);
            }
        } else if ty == BaseType::Array {
            if let Some(r) = &f.struct_ref {
                out.push((r.clone(), extra_depth + 1));
            }
            if let Some(elem) = &f.element {
                let d = collect_direct_refs_in_fields(
                    std::slice::from_ref(elem.as_ref()),
                    out,
                    extra_depth + 1,
                );
                max_inline = max_inline.max(d);
            }
        }
    }
    max_inline
}

fn dfs_struct_depth(
    name: &str,
    schema: &StructSchema,
    state: &mut BTreeMap<String, VisitColor>,
    st: &mut ValState,
) -> VisitColor {
    if let Some(color) = state.get(name).copied() {
        return match color {
            VisitColor::Visiting => {
                st.push_err(format!("structs.{}: cyclic struct_ref detected", name));
                VisitColor::Cycle
            }
            other => other,
        };
    }
    state.insert(name.to_string(), VisitColor::Visiting);
    let mut max_d = 1usize;
    let mut has_cycle = false;
    if let Some(fields) = schema.structs.get(name) {
        let mut refs = Vec::new();
        let inline_d = collect_direct_refs_in_fields(fields, &mut refs, 0);
        max_d = max_d.max(inline_d.saturating_add(1));
        for (target, hop) in refs {
            if schema.structs.contains_key(&target) {
                match dfs_struct_depth(&target, schema, state, st) {
                    VisitColor::Cycle => has_cycle = true,
                    VisitColor::Done(sub) => max_d = max_d.max(hop.saturating_add(sub)),
                    VisitColor::Visiting => has_cycle = true,
                }
            }
        }
    }
    let final_state = if has_cycle {
        VisitColor::Cycle
    } else {
        VisitColor::Done(max_d)
    };
    state.insert(name.to_string(), final_state);
    final_state
}

fn check_struct_graph_cycles_and_depth(schema: &StructSchema, st: &mut ValState) {
    let mut state: BTreeMap<String, VisitColor> = BTreeMap::new();
    for name in schema.structs.keys() {
        if let VisitColor::Done(d) = dfs_struct_depth(name, schema, &mut state, st)
            && d > MAX_EVAL_DEPTH
        {
            st.push_err(format!(
                "structs.{}: nesting depth ({}) exceeds MAX_EVAL_DEPTH ({})",
                name, d, MAX_EVAL_DEPTH
            ));
        }
    }
    let mut root_refs = Vec::new();
    let root_inline = collect_direct_refs_in_fields(&schema.fields, &mut root_refs, 0);
    if root_inline > MAX_EVAL_DEPTH {
        st.push_err(format!(
            "fields: inline nesting depth ({}) exceeds MAX_EVAL_DEPTH ({})",
            root_inline, MAX_EVAL_DEPTH
        ));
    }
    for (target, hop) in root_refs {
        if let Some(VisitColor::Done(d)) = state.get(&target)
            && hop.saturating_add(*d) > MAX_EVAL_DEPTH
        {
            st.push_err(format!(
                "fields -> struct_ref '{}': nesting depth exceeds MAX_EVAL_DEPTH ({})",
                target, MAX_EVAL_DEPTH
            ));
        }
    }
}

// ---------- Field List & Per-Field Validation ----------

fn validate_field_list(
    schema: &StructSchema,
    fields: &[FieldSpec],
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) {
    if depth > MAX_EVAL_DEPTH {
        st.push_err(format!(
            "{}: nesting depth exceeds MAX_EVAL_DEPTH ({})",
            ctx, MAX_EVAL_DEPTH
        ));
        return;
    }
    scope.push(BTreeMap::new());
    let mut seen_names: BTreeSet<&str> = BTreeSet::new();
    for (idx, field) in fields.iter().enumerate() {
        if st.is_saturated() || !st.count_field() {
            break;
        }
        let fctx = format!("{}[{}] ('{}')", ctx, idx, field.name);
        validate_ident(&field.name, &fctx, st);
        if !field.name.is_empty() && !seen_names.insert(field.name.as_str()) {
            st.push_err(format!(
                "{}: duplicate field name '{}' in struct scope",
                fctx, field.name
            ));
        }
        let parsed_ty = validate_single_field(schema, field, &fctx, scope, depth, st);
        if let Some(ty) = parsed_ty
            && let Some(frame) = scope.last_mut()
        {
            frame.insert(field.name.clone(), ty);
        }
    }
    scope.pop();
}

fn lookup_scope(scope: &[BTreeMap<String, BaseType>], name: &str) -> Option<BaseType> {
    for frame in scope.iter().rev() {
        if let Some(&ty) = frame.get(name) {
            return Some(ty);
        }
    }
    None
}

fn format_scope_names(scope: &[BTreeMap<String, BaseType>]) -> String {
    let mut names = BTreeSet::new();
    for frame in scope {
        for k in frame.keys() {
            names.insert(k.as_str());
        }
    }
    let total = names.len();
    let shown: Vec<&str> = names.into_iter().take(MAX_SCOPE_HINT_NAMES).collect();
    if total > MAX_SCOPE_HINT_NAMES {
        format!(
            "{}, ... (+{} more)",
            shown.join(", "),
            total - MAX_SCOPE_HINT_NAMES
        )
    } else {
        shown.join(", ")
    }
}

fn check_int_field_ref(
    scope: &[BTreeMap<String, BaseType>],
    ref_name: &str,
    ctx: &str,
    st: &mut ValState,
) -> Option<BaseType> {
    match lookup_scope(scope, ref_name) {
        Some(ty) if ty.is_int() => Some(ty),
        Some(_) => {
            st.push_err(format!(
                "{}: referenced field '{}' is not an integer scalar",
                ctx, ref_name
            ));
            None
        }
        None => {
            st.push_err(format!(
                "{}: unknown or forward-referenced field '{}' (in scope: [{}])",
                ctx,
                ref_name,
                format_scope_names(scope)
            ));
            None
        }
    }
}

fn validate_single_field(
    schema: &StructSchema,
    field: &FieldSpec,
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) -> Option<BaseType> {
    let Some((ty, suffix_endian)) = BaseType::parse_with_endian(&field.field_type) else {
        st.push_err(format!("{}: unknown field type '{}'", ctx, field.field_type));
        return None;
    };
    if let (Some(se), Some(fe)) = (suffix_endian, field.endian)
        && se != fe
    {
        st.push_err(format!(
            "{}: endian '{}' conflicts with type '{}'",
            ctx,
            fe.as_str(),
            field.field_type
        ));
    }
    validate_attribute_applicability(field, ty, suffix_endian, ctx, st);
    validate_positioning_and_when(field, ctx, scope, st);
    if ty != BaseType::Array {
        validate_annotations_and_display(schema, field, ty, ctx, st);
    }
    validate_type_specifics(schema, field, ty, ctx, scope, depth, st);
    Some(ty)
}

fn validate_attribute_applicability(
    field: &FieldSpec,
    ty: BaseType,
    suffix_endian: Option<crate::schema::Endian>,
    ctx: &str,
    st: &mut ValState,
) {
    let accepts_count = ty.is_fixed_len_counted() || ty.is_utf16() || ty == BaseType::Array;
    if !accepts_count && (field.count.is_some() || field.count_field.is_some()) {
        st.push_err(format!(
            "{}: count/count_field is not applicable to '{}'",
            ctx, field.field_type
        ));
    }
    if ty != BaseType::Array && (field.repeat_until_eof || field.element.is_some() || field.element_type.is_some()) {
        st.push_err(format!(
            "{}: repeat_until_eof/element/element_type only apply to 'array'",
            ctx
        ));
    }
    if ty != BaseType::Struct && field.fields.is_some() {
        st.push_err(format!("{}: inline 'fields' only applies to 'struct'", ctx));
    }
    if !matches!(ty, BaseType::Struct | BaseType::Array) && field.struct_ref.is_some() {
        st.push_err(format!("{}: 'struct_ref' only applies to 'struct' or 'array'", ctx));
    }
    if !ty.is_utf16() && field.null_terminated {
        st.push_err(format!("{}: 'null_terminated' only applies to utf16le/utf16be", ctx));
    }
    let accepts_max_len = ty == BaseType::Cstr || (ty.is_utf16() && field.null_terminated);
    if !accepts_max_len && field.max_len.is_some() {
        st.push_err(format!(
            "{}: 'max_len' only applies to cstr or null_terminated utf16",
            ctx
        ));
    }
    let accepts_trim = matches!(ty, BaseType::Bytes | BaseType::Ascii | BaseType::Utf8 | BaseType::Utf16Le | BaseType::Utf16Be);
    if !accepts_trim && field.trim_nul {
        st.push_err(format!("{}: 'trim_nul' only applies to string/bytes fields", ctx));
    }
    let accepts_endian = matches!(
        ty,
        BaseType::U16 | BaseType::I16 | BaseType::U32 | BaseType::I32 | BaseType::U64 | BaseType::I64
            | BaseType::F32 | BaseType::F64 | BaseType::Struct | BaseType::Array
    );
    if !accepts_endian && (field.endian.is_some() || field.endian_switch.is_some()) {
        st.push_err(format!(
            "{}: endian/endian_switch is not applicable to '{}'",
            ctx, field.field_type
        ));
    }
    if field.endian_switch.is_some() && (field.endian.is_some() || suffix_endian.is_some()) {
        st.push_err(format!(
            "{}: cannot combine endian_switch with explicit endian or endian-suffixed type",
            ctx
        ));
    }
}

fn validate_positioning_and_when(
    field: &FieldSpec,
    ctx: &str,
    scope: &[BTreeMap<String, BaseType>],
    st: &mut ValState,
) {
    if let Some(OffsetSpec::FromField(ff)) = &field.offset {
        check_int_field_ref(scope, &ff.from_field, &format!("{}.offset.from_field", ctx), st);
    }
    if let Some(sw) = &field.endian_switch {
        let ref_ty = check_int_field_ref(
            scope,
            &sw.field,
            &format!("{}.endian_switch.field", ctx),
            st,
        );
        if sw.le == sw.be {
            st.push_err(format!("{}.endian_switch: le and be sentinel values must differ", ctx));
        }
        if let Some((lo, hi)) = ref_ty.and_then(BaseType::int_bounds)
            && (sw.le.0 < lo || sw.le.0 > hi || sw.be.0 < lo || sw.be.0 > hi)
        {
            st.push_err(format!(
                "{}.endian_switch: le/be sentinel out of range for '{}'",
                ctx, sw.field
            ));
        }
    }
    if let Some(when) = &field.when {
        let ref_ty = check_int_field_ref(scope, &when.field, &format!("{}.when.field", ctx), st);
        validate_when_predicate(when, ref_ty, ctx, st);
    }
}

fn validate_when_predicate(
    when: &crate::schema::WhenSpec,
    ref_ty: Option<BaseType>,
    ctx: &str,
    st: &mut ValState,
) {
    match (when.op, &when.value) {
        (ConditionOp::In, ConditionValue::List(v)) if v.is_empty() => {
            st.push_err(format!("{}.when: 'in' list cannot be empty", ctx));
        }
        (ConditionOp::In, ConditionValue::List(v)) if v.len() > MAX_WHEN_IN_VALUES => {
            st.push_err(format!(
                "{}.when: 'in' list length exceeds limit ({})",
                ctx, MAX_WHEN_IN_VALUES
            ));
        }
        (ConditionOp::In, ConditionValue::Single(_)) => {
            st.push_err(format!("{}.when: 'in' operator requires an array value", ctx));
        }
        (op, ConditionValue::List(_)) if op != ConditionOp::In => {
            st.push_err(format!("{}.when: operator requires a scalar integer value", ctx));
        }
        (ConditionOp::BitSet | ConditionOp::BitClear, ConditionValue::Single(lit)) => {
            if lit.0 <= 0 || lit.0 > u64::MAX as i128 {
                st.push_err(format!("{}.when: bit mask must be a non-zero u64", ctx));
            } else if let Some(bits) = ref_ty.and_then(BaseType::int_bits) {
                let max_mask: u64 = if bits >= U64_BITS { u64::MAX } else { (1u64 << bits) - 1 };
                if lit.0 > i128::from(max_mask) {
                    st.push_err(format!(
                        "{}.when: bit mask exceeds {}-bit width of '{}'",
                        ctx, bits, when.field
                    ));
                }
            }
        }
        _ => {}
    }
}

fn validate_annotations_and_display(
    schema: &StructSchema,
    field: &FieldSpec,
    ty: BaseType,
    ctx: &str,
    st: &mut ValState,
) {
    let has_enum = field.enum_ref.is_some() || field.enum_values.is_some();
    let has_flags = field.flags_ref.is_some() || field.flag_bits.is_some();
    if field.enum_ref.is_some() && field.enum_values.is_some() {
        st.push_err(format!("{}: cannot specify both enum_ref and enum_values", ctx));
    }
    if field.flags_ref.is_some() && field.flag_bits.is_some() {
        st.push_err(format!("{}: cannot specify both flags_ref and flag_bits", ctx));
    }
    if has_enum && has_flags {
        st.push_err(format!("{}: cannot combine enum and bitflags on the same field", ctx));
    }
    if has_enum && !ty.is_int() {
        st.push_err(format!("{}: enum requires an integer field type", ctx));
    }
    if has_flags && !ty.is_unsigned_int() {
        st.push_err(format!("{}: bitflags requires an unsigned integer field type", ctx));
    }
    if let Some(er) = &field.enum_ref {
        if let Some(tbl) = schema.enums.get(er) {
            validate_enum_range(tbl, ty, ctx, st);
        } else {
            st.push_err(format!("{}: unknown enum_ref '{}'", ctx, er));
        }
    }
    if let Some(ev) = &field.enum_values {
        validate_int_map(ev, &format!("{}.enum_values", ctx), false, st);
        validate_enum_range(ev, ty, ctx, st);
    }
    if let Some(fr) = &field.flags_ref {
        if let Some(tbl) = schema.bitflags.get(fr) {
            validate_flag_width(tbl, ty, ctx, st);
        } else {
            st.push_err(format!("{}: unknown flags_ref '{}'", ctx, fr));
        }
    }
    if let Some(fb) = &field.flag_bits {
        validate_int_map(fb, &format!("{}.flag_bits", ctx), true, st);
        validate_flag_width(fb, ty, ctx, st);
    }
    validate_display_and_expect(field, ty, has_enum, has_flags, ctx, st);
}

fn validate_enum_range(
    tbl: &BTreeMap<String, String>,
    ty: BaseType,
    ctx: &str,
    st: &mut ValState,
) {
    if tbl.len() > MAX_TABLE_ENTRIES {
        return;
    }
    let Some((lo, hi)) = ty.int_bounds() else {
        return;
    };
    for k in tbl.keys() {
        if let Ok(v) = parse_int_lit_str(k)
            && (v < lo || v > hi)
        {
            st.push_err(format!("{}: enum key '{}' out of range for field type", ctx, k));
        }
    }
}

fn validate_flag_width(
    tbl: &BTreeMap<String, String>,
    ty: BaseType,
    ctx: &str,
    st: &mut ValState,
) {
    if tbl.len() > MAX_TABLE_ENTRIES {
        return;
    }
    let Some((_, hi)) = ty.int_bounds() else {
        return;
    };
    for k in tbl.keys() {
        if let Ok(v) = parse_int_lit_str(k)
            && v > hi
        {
            st.push_err(format!("{}: bitflag mask '{}' exceeds width of field type", ctx, k));
        }
    }
}

fn validate_display_and_expect(
    field: &FieldSpec,
    ty: BaseType,
    has_enum: bool,
    has_flags: bool,
    ctx: &str,
    st: &mut ValState,
) {
    if has_enum
        && !matches!(
            field.display,
            DisplayFormat::Auto | DisplayFormat::Dec | DisplayFormat::Hex | DisplayFormat::Bin | DisplayFormat::Oct
        )
    {
        st.push_err(format!("{}: incompatible display format with enum", ctx));
    }
    if has_flags && !matches!(field.display, DisplayFormat::Auto | DisplayFormat::Hex) {
        st.push_err(format!("{}: incompatible display format with bitflags", ctx));
    }
    validate_display_type(field, ty, ctx, st);
    validate_expect_value(field, ty, ctx, st);
}

fn validate_display_type(field: &FieldSpec, ty: BaseType, ctx: &str, st: &mut ValState) {
    match field.display {
        DisplayFormat::Auto => {}
        DisplayFormat::Hex if !ty.is_int() && ty != BaseType::Bytes => {
            st.push_err(format!("{}: hex display requires an integer or bytes field", ctx));
        }
        DisplayFormat::Ascii if ty != BaseType::U8 && ty != BaseType::Bytes => {
            st.push_err(format!("{}: ascii display requires u8 or bytes field", ctx));
        }
        DisplayFormat::Dec | DisplayFormat::Bin | DisplayFormat::Oct if !ty.is_int() => {
            st.push_err(format!("{}: dec/bin/oct display requires an integer field", ctx));
        }
        DisplayFormat::Ipv4 => {
            let ok = ty == BaseType::U32
                || (ty == BaseType::Bytes && field.count.is_none_or(|c| c == IPV4_BYTES));
            if !ok {
                st.push_err(format!("{}: ipv4 display requires u32 or 4-byte bytes field", ctx));
            }
        }
        DisplayFormat::Ipv6 => {
            let ok = ty == BaseType::Bytes && field.count.is_none_or(|c| c == IPV6_BYTES);
            if !ok {
                st.push_err(format!("{}: ipv6 display requires 16-byte bytes field", ctx));
            }
        }
        DisplayFormat::UnixTs
            if !matches!(ty, BaseType::U32 | BaseType::I32 | BaseType::U64 | BaseType::I64) =>
        {
            st.push_err(format!("{}: unix_ts display requires u32/i32/u64/i64", ctx));
        }
        _ => {}
    }
}

fn validate_expect_value(field: &FieldSpec, ty: BaseType, ctx: &str, st: &mut ValState) {
    let Some(exp) = &field.expect else {
        return;
    };
    if matches!(ty, BaseType::Padding | BaseType::Struct | BaseType::Array) {
        st.push_err(format!("{}: expect is not supported on padding/struct/array", ctx));
    } else if ty.is_int() {
        match parse_int_lit_str(exp) {
            Ok(v) => {
                if let Some((lo, hi)) = ty.int_bounds()
                    && (v < lo || v > hi)
                {
                    st.push_err(format!("{}: expect '{}' out of range for field type", ctx, exp));
                }
            }
            Err(e) => st.push_err(format!("{}.expect: {}", ctx, e)),
        }
    } else if ty == BaseType::Bytes {
        match parse_hex_bytes(exp, MAX_EXPECT_HEX_BYTES) {
            Ok(parsed) => {
                if let Some(c) = field.count
                    && parsed.len() != c
                {
                    st.push_err(format!(
                        "{}.expect: hex length ({}B) does not match static count ({}B)",
                        ctx,
                        parsed.len(),
                        c
                    ));
                }
            }
            Err(e) => st.push_err(format!("{}.expect: {}", ctx, e)),
        }
    }
}

fn validate_type_specifics(
    schema: &StructSchema,
    field: &FieldSpec,
    ty: BaseType,
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) {
    if ty.is_fixed_len_counted() {
        validate_counted_bytes_field(field, ty, ctx, scope, st);
    } else if ty == BaseType::Cstr {
        if let Some(ml) = field.max_len
            && (ml == 0 || ml > MAX_CSTR_LEN)
        {
            st.push_err(format!("{}: cstr max_len ({}) must be in 1..={}", ctx, ml, MAX_CSTR_LEN));
        }
    } else if ty.is_utf16() {
        validate_utf16_field(field, ctx, scope, st);
    } else if ty == BaseType::Struct {
        validate_struct_field(schema, field, ctx, scope, depth, st);
    } else if ty == BaseType::Array {
        validate_array_field(schema, field, ctx, scope, depth, st);
    }
}

fn validate_counted_bytes_field(
    field: &FieldSpec,
    ty: BaseType,
    ctx: &str,
    scope: &[BTreeMap<String, BaseType>],
    st: &mut ValState,
) {
    match (field.count, &field.count_field) {
        (Some(_), Some(_)) => st.push_err(format!("{}: specify either count or count_field, not both", ctx)),
        (None, None) => st.push_err(format!("{}: requires count or count_field", ctx)),
        (Some(c), None) if ty != BaseType::Padding && c > MAX_BYTES_FIELD_LEN => {
            st.push_err(format!(
                "{}: static count ({}) exceeds MAX_BYTES_FIELD_LEN ({})",
                ctx, c, MAX_BYTES_FIELD_LEN
            ));
        }
        (None, Some(cf)) => {
            check_int_field_ref(scope, cf, &format!("{}.count_field", ctx), st);
        }
        _ => {}
    }
}

fn validate_utf16_field(
    field: &FieldSpec,
    ctx: &str,
    scope: &[BTreeMap<String, BaseType>],
    st: &mut ValState,
) {
    let modes = usize::from(field.count.is_some())
        + usize::from(field.count_field.is_some())
        + usize::from(field.null_terminated);
    if modes != 1 {
        st.push_err(format!(
            "{}: utf16 requires exactly one of count, count_field, or null_terminated=true",
            ctx
        ));
    }
    if let Some(c) = field.count
        && c > MAX_UTF16_UNITS
    {
        st.push_err(format!("{}: utf16 count ({}) exceeds {}", ctx, c, MAX_UTF16_UNITS));
    }
    if let Some(cf) = &field.count_field {
        check_int_field_ref(scope, cf, &format!("{}.count_field", ctx), st);
    }
    if let Some(ml) = field.max_len
        && (ml == 0 || ml > MAX_UTF16_CSTR_UNITS)
    {
        st.push_err(format!(
            "{}: utf16 max_len ({}) must be in 1..={}",
            ctx, ml, MAX_UTF16_CSTR_UNITS
        ));
    }
}

fn validate_struct_field(
    schema: &StructSchema,
    field: &FieldSpec,
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) {
    match (&field.struct_ref, &field.fields) {
        (Some(_), Some(_)) | (None, None) => {
            st.push_err(format!(
                "{}: struct requires exactly one of struct_ref or inline fields",
                ctx
            ));
        }
        (Some(sr), None) => {
            if !schema.structs.contains_key(sr) {
                st.push_err(format!("{}: unknown struct_ref '{}'", ctx, sr));
            }
        }
        (None, Some(sub)) => {
            if sub.is_empty() {
                st.push_err(format!("{}: inline struct fields cannot be empty", ctx));
            }
            validate_field_list(schema, sub, ctx, scope, depth + 1, st);
        }
    }
}

fn validate_array_field(
    schema: &StructSchema,
    field: &FieldSpec,
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) {
    if depth >= MAX_EVAL_DEPTH {
        st.push_err(format!("{}: array nesting exceeds MAX_EVAL_DEPTH ({})", ctx, MAX_EVAL_DEPTH));
        return;
    }
    let count_modes = usize::from(field.count.is_some())
        + usize::from(field.count_field.is_some())
        + usize::from(field.repeat_until_eof);
    if count_modes != 1 {
        st.push_err(format!(
            "{}: array requires exactly one of count, count_field, or repeat_until_eof=true",
            ctx
        ));
    }
    if let Some(c) = field.count
        && c > MAX_ARRAY_ELEMENTS
    {
        st.push_err(format!(
            "{}: static array count ({}) exceeds MAX_ARRAY_ELEMENTS ({})",
            ctx, c, MAX_ARRAY_ELEMENTS
        ));
    }
    if let Some(cf) = &field.count_field {
        check_int_field_ref(scope, cf, &format!("{}.count_field", ctx), st);
    }
    validate_array_element_kind(schema, field, ctx, scope, depth, st);
}

fn validate_array_element_kind(
    schema: &StructSchema,
    field: &FieldSpec,
    ctx: &str,
    scope: &mut Vec<BTreeMap<String, BaseType>>,
    depth: usize,
    st: &mut ValState,
) {
    let elem_modes = usize::from(field.element.is_some())
        + usize::from(field.element_type.is_some())
        + usize::from(field.struct_ref.is_some());
    if elem_modes != 1 {
        st.push_err(format!(
            "{}: array requires exactly one of element, element_type, or struct_ref",
            ctx
        ));
        return;
    }
    let has_elem_annotations = field.enum_ref.is_some()
        || field.enum_values.is_some()
        || field.flags_ref.is_some()
        || field.flag_bits.is_some()
        || field.display != DisplayFormat::Auto
        || field.expect.is_some();

    if let Some(et) = &field.element_type {
        match BaseType::parse_with_endian(et) {
            Some((bt, se)) if bt.is_scalar() => {
                if let (Some(se_val), Some(fe_val)) = (se, field.endian)
                    && se_val != fe_val
                {
                    st.push_err(format!(
                        "{}: endian '{}' conflicts with element_type '{}'",
                        ctx,
                        fe_val.as_str(),
                        et
                    ));
                }
                validate_annotations_and_display(schema, field, bt, ctx, st);
            }
            _ => st.push_err(format!(
                "{}.element_type: '{}' must be a fixed scalar type (use 'element' for complex types)",
                ctx, et
            )),
        }
    } else if let Some(sr) = &field.struct_ref {
        if has_elem_annotations {
            st.push_err(format!("{}: display/enum/bitflags/expect not valid on array with struct_ref", ctx));
        }
        if !schema.structs.contains_key(sr) {
            st.push_err(format!("{}: unknown struct_ref '{}'", ctx, sr));
        }
    } else if let Some(elem) = &field.element {
        if has_elem_annotations {
            st.push_err(format!("{}: place display/enum/bitflags/expect on 'element', not outer array", ctx));
        }
        if !st.count_field() {
            return;
        }
        let ectx = format!("{}.element", ctx);
        if !elem.name.is_empty() {
            validate_ident(&elem.name, &ectx, st);
        }
        validate_single_field(schema, elem, &ectx, scope, depth + 1, st);
    }
}
