//! MCP `derive_slot` tool schema, strict argument validation, Pure-TOON v4.4 DTO,
//! and dispatch handler on [`McpServer`] (Stage 3B).

use serde::Serialize;

use crate::app_config::McpConfig;
use crate::config::{MAX_DERIVED_SLOT_LABEL_BYTES, MAX_MCP_COLS, MAX_MCP_ROWS};
use crate::mcp::{McpError, McpServer};
use crate::mcp_schemas::{
    append_indented_toon_section, parse_optional_bool, parse_optional_offset_or_size,
    parse_optional_slot_id, parse_optional_str, parse_optional_viewport_dims,
};
use crate::mcp_toon::{encode_dto_toon, ToonEncode};
use crate::search_context::printable_ascii_preview;
use crate::slots::SlotId;
use crate::toon::{encode_hex_lower, ToonWriter};
use crate::transform::{
    parse_hex_key, parse_utf8_key, validate_explicit_input_len, DeriveSlotRequest, TransformStep,
    DEFAULT_DERIVED_MAX_OUTPUT_BYTES, HARD_MAX_DERIVED_OUTPUT_BYTES, MAX_TRANSFORM_STEPS,
};

const MAX_BIT_ROTATE: u64 = 7;

/// Allowed top-level parameter keys for `derive_slot` (`additionalProperties: false`).
pub(crate) const DERIVE_SLOT_ALLOWED_KEYS: &[&str] = &[
    "slot_id",
    "offset",
    "from_cursor",
    "length",
    "op",
    "key_hex",
    "key_utf8",
    "shift",
    "rot_mode",
    "bits",
    "url_safe",
    "ignore_whitespace",
    "steps",
    "label",
    "focus",
    "max_output_bytes",
    "include_viewport",
    "cols",
    "rows",
];

const SINGLE_OP_PARAM_KEYS: &[&str] = &[
    "key_hex",
    "key_utf8",
    "shift",
    "rot_mode",
    "bits",
    "url_safe",
    "ignore_whitespace",
];

const STEP_OBJECT_ALLOWED_KEYS: &[&str] = &[
    "op",
    "key_hex",
    "key_utf8",
    "shift",
    "rot_mode",
    "bits",
    "url_safe",
    "ignore_whitespace",
];

/// Pure-TOON v4.4 response DTO for `derive_slot`.
#[derive(Debug, Clone, Serialize)]
pub struct DeriveSlotDto {
    pub status: &'static str,
    pub slot_id: String,
    pub uri: String,
    pub focused: bool,
    pub is_derived: bool,
    pub backing: String,
    pub source_slot_id: String,
    pub source_start: u64,
    pub source_end: u64,
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub producer: String,
    pub stale_source: bool,
    pub preview_hex: String,
    pub preview_ascii: String,
    pub preview_truncated: bool,
    pub evicted_slots: Vec<String>,
    pub total_ram_bytes: u64,
    pub memory_budget_bytes: u64,
}

impl ToonEncode for DeriveSlotDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_str("uri", &self.uri);
        w.write_field_bool("focused", self.focused);
        w.write_field_bool("is_derived", self.is_derived);
        w.write_field_str("backing", &self.backing);
        w.write_field_str("source_slot_id", &self.source_slot_id);
        w.write_field_u64("source_start", self.source_start);
        w.write_field_u64("source_end", self.source_end);
        w.write_field_u64("input_bytes", self.input_bytes as u64);
        w.write_field_u64("output_bytes", self.output_bytes as u64);
        w.write_field_str("producer", &self.producer);
        w.write_field_bool("stale_source", self.stale_source);
        w.write_field_str("preview_hex", &self.preview_hex);
        w.write_field_str("preview_ascii", &self.preview_ascii);
        w.write_field_bool("preview_truncated", self.preview_truncated);
        w.write_str_array_field("evicted_slots", &self.evicted_slots);
        w.write_field_u64("total_ram_bytes", self.total_ram_bytes);
        w.write_field_u64("memory_budget_bytes", self.memory_budget_bytes);
    }
}

struct ParsedDeriveArgs {
    slot_id: Option<SlotId>,
    offset: Option<u64>,
    from_cursor: bool,
    length: Option<u64>,
    steps: Vec<TransformStep>,
    label: Option<String>,
    focus: bool,
    max_output_bytes: usize,
    include_viewport: bool,
    cols: Option<usize>,
    rows: Option<usize>,
}

fn step_op_properties() -> serde_json::Value {
    serde_json::json!({
        "op": {
            "type": "string",
            "enum": ["slice", "xor", "rot", "rol", "ror", "zlib", "gzip", "deflate", "base64", "hex_decode"],
            "description": "Transform operation to apply."
        },
        "key_hex": {
            "type": "string",
            "description": "Hex repeating XOR key (spaces and single optional 0x prefix allowed; mutually exclusive with key_utf8; op='xor' only)."
        },
        "key_utf8": {
            "type": "string",
            "description": "UTF-8 repeating XOR key (mutually exclusive with key_hex; op='xor' only)."
        },
        "shift": {
            "type": "integer",
            "minimum": i16::MIN,
            "maximum": i16::MAX,
            "description": "Signed shift for op='rot' (-32768..=32767)."
        },
        "rot_mode": {
            "type": "string",
            "enum": ["byte", "ascii"],
            "description": "Rotation mode for op='rot': 'byte' (mod 256, default) or 'ascii' (A-Z/a-z mod 26)."
        },
        "bits": {
            "type": "integer",
            "minimum": 1,
            "maximum": 7,
            "description": "Bit count (1..=7) for op='rol' or op='ror'."
        },
        "url_safe": {
            "type": "boolean",
            "default": false,
            "description": "Use URL-safe Base64 alphabet for op='base64' (default false)."
        },
        "ignore_whitespace": {
            "type": "boolean",
            "default": true,
            "description": "Strip ASCII whitespace before Base64 decode for op='base64' (default true)."
        }
    })
}

fn derive_slot_output_and_range_props() -> serde_json::Map<String, serde_json::Value> {
    let base = serde_json::json!({
        "slot_id": {
            "type": ["string", "integer"],
            "description": "Optional source slot_id (e.g. 's1' or 1). Defaults to the active Focus Slot."
        },
        "offset": {
            "type": ["integer", "string"],
            "description": "Start byte offset in source slot (default 0; supports hex '0x100' or size suffixes; mutually exclusive with from_cursor=true)."
        },
        "from_cursor": {
            "type": "boolean",
            "default": false,
            "description": "When true, start carving at target slot's current cursor offset (mutually exclusive with offset)."
        },
        "length": {
            "type": ["integer", "string"],
            "description": "Byte length to carve (1..=64MiB). If omitted, reads to EOF when remaining <= 16MiB."
        },
        "label": {
            "type": "string",
            "description": "Optional slug for derived://s{id}/{label} (max 128 bytes; auto-generated if omitted)."
        },
        "focus": {
            "type": "boolean",
            "default": true,
            "description": "Focus the new derived slot immediately (default true)."
        },
        "max_output_bytes": {
            "type": ["integer", "string"],
            "description": "Maximum transformed output size in bytes (1..=64MiB, default 16MiB; also bounded by live slot RAM headroom)."
        },
        "include_viewport": {
            "type": "boolean",
            "default": false,
            "description": "When true, append the initial TOON viewport of the derived slot."
        },
        "cols": {
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_MCP_COLS,
            "description": "Optional viewport columns when include_viewport=true."
        },
        "rows": {
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_MCP_ROWS,
            "description": "Optional viewport rows when include_viewport=true."
        }
    });
    match base {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    }
}

/// JSON Schema definition for the `derive_slot` MCP core tool.
pub(crate) fn derive_slot_tool_schema() -> serde_json::Value {
    let step_props = step_op_properties();
    let step_item_schema = serde_json::json!({
        "type": "object",
        "properties": step_props,
        "required": ["op"],
        "additionalProperties": false
    });
    let mut props = derive_slot_output_and_range_props();
    if let serde_json::Value::Object(step_map) = step_props {
        props.extend(step_map);
    }
    props.insert(
        "steps".to_string(),
        serde_json::json!({
            "type": "array",
            "minItems": 1,
            "maxItems": MAX_TRANSFORM_STEPS,
            "items": step_item_schema,
            "description": "Ordered 1..=8 transform pipeline steps (mutually exclusive with top-level op)."
        }),
    );
    serde_json::json!({
        "name": "derive_slot",
        "description": "Carve [offset, offset+length) (half-open) from a Focus, Ambient, or existing derived:// slot, apply 1..=8 bounded in-memory transforms (slice, xor, rot, rol, ror, zlib, gzip, deflate, base64, hex_decode), and open the result as a read-only RAM-budgeted derived:// slot.",
        "inputSchema": {
            "type": "object",
            "properties": serde_json::Value::Object(props),
            "additionalProperties": false
        }
    })
}

fn parse_derive_slot_args(
    args: &serde_json::Value,
    mcp_config: &McpConfig,
) -> Result<ParsedDeriveArgs, McpError> {
    let slot_id = parse_optional_slot_id(args)?;
    let offset = parse_optional_offset_or_size(args, "offset")?;
    let from_cursor = parse_optional_bool(args, "from_cursor")?.unwrap_or(false);
    if from_cursor && offset.is_some() {
        return Err(McpError::InvalidArgs(
            "Parameters 'from_cursor=true' and 'offset' cannot be combined".to_string(),
        ));
    }
    let length = parse_optional_offset_or_size(args, "length")?;
    if let Some(len) = length {
        validate_explicit_input_len(len).map_err(|e| McpError::InvalidArgs(e.to_string()))?;
    }
    let steps = parse_mcp_pipeline(args)?;
    let label = parse_optional_str(args, "label")?.map(String::from);
    if let Some(ref lbl) = label {
        if lbl.len() > MAX_DERIVED_SLOT_LABEL_BYTES {
            return Err(McpError::InvalidArgs(format!(
                "Parameter 'label' exceeds {} bytes",
                MAX_DERIVED_SLOT_LABEL_BYTES
            )));
        }
    }
    let focus = parse_optional_bool(args, "focus")?.unwrap_or(true);
    let max_output_bytes = parse_max_output_bytes(args)?;
    let include_viewport = parse_optional_bool(args, "include_viewport")?.unwrap_or(false);
    let (cols, rows) = parse_optional_viewport_dims(args, mcp_config)?;
    Ok(ParsedDeriveArgs {
        slot_id,
        offset,
        from_cursor,
        length,
        steps,
        label,
        focus,
        max_output_bytes,
        include_viewport,
        cols,
        rows,
    })
}

fn parse_max_output_bytes(args: &serde_json::Value) -> Result<usize, McpError> {
    let Some(raw) = parse_optional_offset_or_size(args, "max_output_bytes")? else {
        return Ok(DEFAULT_DERIVED_MAX_OUTPUT_BYTES);
    };
    if raw == 0 || raw > HARD_MAX_DERIVED_OUTPUT_BYTES as u64 {
        return Err(McpError::InvalidArgs(format!(
            "Parameter 'max_output_bytes' must be between 1 and {} bytes",
            HARD_MAX_DERIVED_OUTPUT_BYTES
        )));
    }
    Ok(raw as usize)
}

fn has_non_null_key(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    obj.get(key).is_some_and(|v| !v.is_null())
}

fn parse_mcp_pipeline(args: &serde_json::Value) -> Result<Vec<TransformStep>, McpError> {
    let Some(obj) = args.as_object() else {
        return Err(McpError::InvalidArgs("arguments must be a JSON object".to_string()));
    };
    let has_op = has_non_null_key(obj, "op");
    let steps_val = obj.get("steps").filter(|v| !v.is_null());
    let orphan_param = SINGLE_OP_PARAM_KEYS.iter().find(|&&k| has_non_null_key(obj, k));

    if has_op && steps_val.is_some() {
        return Err(McpError::InvalidArgs(
            "Parameters 'op' and 'steps' are mutually exclusive".to_string(),
        ));
    }
    if let Some(steps_json) = steps_val {
        if let Some(k) = orphan_param {
            return Err(McpError::InvalidArgs(format!(
                "Parameter '{}' cannot be combined with 'steps'; place it inside a step object",
                k
            )));
        }
        return parse_mcp_steps_array(steps_json);
    }
    if has_op {
        return Ok(vec![parse_mcp_step_object(obj, "arguments")?]);
    }
    if let Some(k) = orphan_param {
        return Err(McpError::InvalidArgs(format!(
            "Parameter '{}' requires matching 'op'",
            k
        )));
    }
    Ok(vec![TransformStep::Slice])
}

fn parse_mcp_steps_array(val: &serde_json::Value) -> Result<Vec<TransformStep>, McpError> {
    let arr = val.as_array().ok_or_else(|| {
        McpError::InvalidArgs("Parameter 'steps' must be an array of step objects".to_string())
    })?;
    if arr.is_empty() || arr.len() > MAX_TRANSFORM_STEPS {
        return Err(McpError::InvalidArgs(format!(
            "Parameter 'steps' must contain between 1 and {} steps",
            MAX_TRANSFORM_STEPS
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item.as_object().ok_or_else(|| {
            McpError::InvalidArgs(format!("steps[{}] must be a JSON object", idx))
        })?;
        for key in obj.keys() {
            if !STEP_OBJECT_ALLOWED_KEYS.contains(&key.as_str()) {
                return Err(McpError::InvalidArgs(format!(
                    "Unknown parameter '{}' in steps[{}]",
                    key, idx
                )));
            }
        }
        out.push(parse_mcp_step_object(obj, &format!("steps[{}]", idx))?);
    }
    Ok(out)
}

fn reject_disallowed_op_params(
    obj: &serde_json::Map<String, serde_json::Value>,
    op: &str,
    allowed: &[&str],
    ctx: &str,
) -> Result<(), McpError> {
    for &key in SINGLE_OP_PARAM_KEYS {
        if has_non_null_key(obj, key) && !allowed.contains(&key) {
            return Err(McpError::InvalidArgs(format!(
                "Parameter '{}' is not valid for op='{}' in {}",
                key, op, ctx
            )));
        }
    }
    Ok(())
}

fn parse_mcp_step_object(
    obj: &serde_json::Map<String, serde_json::Value>,
    ctx: &str,
) -> Result<TransformStep, McpError> {
    let op = obj
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| McpError::InvalidArgs(format!("Missing string 'op' in {}", ctx)))?;
    match op {
        "slice" => {
            reject_disallowed_op_params(obj, op, &[], ctx)?;
            Ok(TransformStep::Slice)
        }
        "xor" => parse_mcp_xor_step(obj, ctx),
        "rot" => parse_mcp_rot_step(obj, ctx),
        "rol" => Ok(TransformStep::Rol { bits: parse_mcp_bits_step(obj, op, ctx)? }),
        "ror" => Ok(TransformStep::Ror { bits: parse_mcp_bits_step(obj, op, ctx)? }),
        "zlib" => {
            reject_disallowed_op_params(obj, op, &[], ctx)?;
            Ok(TransformStep::Zlib)
        }
        "gzip" => {
            reject_disallowed_op_params(obj, op, &[], ctx)?;
            Ok(TransformStep::Gzip)
        }
        "deflate" => {
            reject_disallowed_op_params(obj, op, &[], ctx)?;
            Ok(TransformStep::Deflate)
        }
        "base64" => parse_mcp_base64_step(obj, ctx),
        "hex_decode" => {
            reject_disallowed_op_params(obj, op, &[], ctx)?;
            Ok(TransformStep::HexDecode)
        }
        other => Err(McpError::InvalidArgs(format!(
            "Unknown transform op '{}' in {}",
            other, ctx
        ))),
    }
}

fn parse_mcp_xor_step(
    obj: &serde_json::Map<String, serde_json::Value>,
    ctx: &str,
) -> Result<TransformStep, McpError> {
    reject_disallowed_op_params(obj, "xor", &["key_hex", "key_utf8"], ctx)?;
    let key_hex = parse_obj_opt_str(obj, "key_hex", ctx)?;
    let key_utf8 = parse_obj_opt_str(obj, "key_utf8", ctx)?;
    match (key_hex, key_utf8) {
        (Some(_), Some(_)) => Err(McpError::InvalidArgs(format!(
            "Parameters 'key_hex' and 'key_utf8' are mutually exclusive in {}",
            ctx
        ))),
        (None, None) => Err(McpError::InvalidArgs(format!(
            "op='xor' requires either 'key_hex' or 'key_utf8' in {}",
            ctx
        ))),
        (Some(hx), None) => Ok(TransformStep::Xor {
            key: parse_hex_key(hx).map_err(|e| McpError::InvalidArgs(e.to_string()))?,
        }),
        (None, Some(ut)) => Ok(TransformStep::Xor {
            key: parse_utf8_key(ut).map_err(|e| McpError::InvalidArgs(e.to_string()))?,
        }),
    }
}

fn parse_mcp_rot_step(
    obj: &serde_json::Map<String, serde_json::Value>,
    ctx: &str,
) -> Result<TransformStep, McpError> {
    reject_disallowed_op_params(obj, "rot", &["shift", "rot_mode"], ctx)?;
    let shift_val = obj.get("shift").ok_or_else(|| {
        McpError::InvalidArgs(format!("op='rot' requires integer 'shift' in {}", ctx))
    })?;
    let shift_i64 = shift_val.as_i64().ok_or_else(|| {
        McpError::InvalidArgs(format!("Parameter 'shift' must be an integer in {}", ctx))
    })?;
    let shift = i16::try_from(shift_i64).map_err(|_| {
        McpError::InvalidArgs(format!(
            "Parameter 'shift' must be within {}..={} in {}",
            i16::MIN,
            i16::MAX,
            ctx
        ))
    })?;
    let ascii_only = match parse_obj_opt_str(obj, "rot_mode", ctx)? {
        None | Some("byte") => false,
        Some("ascii") => true,
        Some(other) => {
            return Err(McpError::InvalidArgs(format!(
                "Invalid rot_mode '{}' in {} (expected 'byte' or 'ascii')",
                other, ctx
            )));
        }
    };
    Ok(TransformStep::Rot { shift, ascii_only })
}

fn parse_mcp_bits_step(
    obj: &serde_json::Map<String, serde_json::Value>,
    op: &str,
    ctx: &str,
) -> Result<u8, McpError> {
    reject_disallowed_op_params(obj, op, &["bits"], ctx)?;
    let raw = obj
        .get("bits")
        .and_then(|v| v.as_u64())
        .filter(|&b| (1..=MAX_BIT_ROTATE).contains(&b))
        .ok_or_else(|| {
            McpError::InvalidArgs(format!(
                "op='{}' requires integer 'bits' in 1..={} in {}",
                op, MAX_BIT_ROTATE, ctx
            ))
        })?;
    Ok(raw as u8)
}

fn parse_mcp_base64_step(
    obj: &serde_json::Map<String, serde_json::Value>,
    ctx: &str,
) -> Result<TransformStep, McpError> {
    reject_disallowed_op_params(obj, "base64", &["url_safe", "ignore_whitespace"], ctx)?;
    let url_safe = parse_obj_opt_bool(obj, "url_safe", ctx)?.unwrap_or(false);
    let ignore_whitespace = parse_obj_opt_bool(obj, "ignore_whitespace", ctx)?.unwrap_or(true);
    Ok(TransformStep::Base64 { url_safe, ignore_whitespace })
}

fn parse_obj_opt_str<'a>(
    obj: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<&'a str>, McpError> {
    let Some(val) = obj.get(key) else { return Ok(None) };
    if val.is_null() { return Ok(None); }
    val.as_str()
        .map(Some)
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be a string in {}", key, ctx)))
}

fn parse_obj_opt_bool(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    ctx: &str,
) -> Result<Option<bool>, McpError> {
    let Some(val) = obj.get(key) else { return Ok(None) };
    if val.is_null() { return Ok(None); }
    val.as_bool()
        .map(Some)
        .ok_or_else(|| McpError::InvalidArgs(format!("Parameter '{}' must be a boolean in {}", key, ctx)))
}

impl McpServer {
    pub(crate) fn tool_derive_slot(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let parsed = parse_derive_slot_args(&args, &self.mcp_config)?;
        let offset = if parsed.from_cursor {
            self.engine
                .resolve_slot_cursor_offset(parsed.slot_id)
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?
        } else {
            parsed.offset.unwrap_or(0)
        };
        let req = DeriveSlotRequest {
            slot_id: parsed.slot_id,
            offset,
            length: parsed.length,
            steps: parsed.steps,
            label: parsed.label,
            focus: parsed.focus,
            max_output_bytes: parsed.max_output_bytes,
        };
        let outcome = self
            .engine
            .derive_slot(&req)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let new_slot_id = outcome.opened.slot_id;
        if outcome.opened.focused {
            self.sync_active_mcp_view();
        }
        let dto = build_derive_slot_dto(
            outcome,
            self.engine.slots.total_ram_bytes(),
            self.engine.slots.memory_budget(),
        );
        let include_structured = self.supports_structured_content();
        let mut result = encode_dto_toon(&dto, &mut self.toon_buf, include_structured);
        if parsed.include_viewport {
            let vp = self.render_formatted_slot_viewport(
                Some(new_slot_id),
                parsed.cols,
                parsed.rows,
            )?;
            append_indented_toon_section(&mut result, "viewport", &vp);
        }
        Ok(result)
    }
}

fn build_derive_slot_dto(
    outcome: crate::transform::DeriveSlotOutcome,
    total_ram_bytes: u64,
    memory_budget_bytes: u64,
) -> DeriveSlotDto {
    DeriveSlotDto {
        status: "ok",
        slot_id: outcome.opened.slot_id.to_string(),
        uri: outcome.uri,
        focused: outcome.opened.focused,
        is_derived: outcome.opened.is_derived,
        backing: outcome.opened.backing.as_str().to_string(),
        source_slot_id: outcome.source_slot_id.to_string(),
        source_start: outcome.source_start,
        source_end: outcome.source_end,
        input_bytes: outcome.input_bytes,
        output_bytes: outcome.output_bytes,
        producer: outcome.producer,
        stale_source: outcome.stale_source,
        preview_hex: encode_hex_lower(&outcome.preview_bytes),
        preview_ascii: printable_ascii_preview(&outcome.preview_bytes),
        preview_truncated: outcome.preview_truncated,
        evicted_slots: outcome
            .opened
            .evicted_slots
            .iter()
            .map(|id| id.to_string())
            .collect(),
        total_ram_bytes,
        memory_budget_bytes,
    }
}
