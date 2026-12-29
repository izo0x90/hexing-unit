//! Declarative binary struct & template engine C-ABI dynamic plugin for `hexing-unit`
//! (`plugin.struct_lens`).

#![deny(unsafe_code)]

pub mod eval;
pub(crate) mod eval_strings;
pub mod format;
pub mod schema;
pub mod templates;
pub mod validate;
pub mod view;

#[cfg(test)]
mod tests;

use hexing_plugin_sdk::text::sanitize_single_line_text;
use hexing_plugin_sdk::{
    HexingPlugin, PluginManifestSpec, ToolContext, TransformContext, export_plugin,
};
use serde::Serialize;
use serde_json::Value;

use crate::eval::{FieldDto, evaluate_schema_with_source};
use crate::format::clamp_display_text;
use crate::schema::{
    DEFAULT_MAX_ROWS, Endian, MAX_EVAL_ROWS, MAX_TOOL_ARGS_BYTES, StructSchema,
    parse_schema_json_value, parse_schema_str,
};
use crate::templates::{builtin_templates, find_template};
use crate::validate::validate_schema;
use crate::view::{STRUCT_LENS_PANES, StructLensViewportState, VIEW_COLS};

pub const PLUGIN_ID: &str = "plugin.struct_lens";
pub const PLUGIN_NAME: &str = "Struct Lens";
pub const PLUGIN_DESC: &str =
    "Declarative binary struct & template overlay engine (JSON/TOML schemas, assertions, conditionals, pointers, enums, bitflags).";

const MIN_MAX_ROWS: usize = 1;

pub const MCP_TOOL_SCHEMA: &str = r#"{
  "tools": [
    {
      "name": "list_templates",
      "description": "List embedded binary struct templates, report which match the current slice, and optionally return the full JSON schema for a template_id.",
      "human_hint": "Discover built-in binary templates (sqlite_header, png_ihdr, zip_local_header, elf64_header, pe_header, etc.) or inspect a template's schema with --arg template_id=pe_header.",
      "agent_hint": "Call first (even before opening a file) to list starter templates or fetch a template's schema_json to fork and refine with apply_schema.",
      "slice_policy": "viewport",
      "inputSchema": {
        "type": "object",
        "properties": {
          "template_id": {
            "type": "string",
            "description": "Optional built-in template ID; when provided, includes full compact schema_json."
          }
        },
        "additionalProperties": false
      }
    },
    {
      "name": "apply_schema",
      "description": "Evaluate a built-in template or custom declarative binary struct schema (JSON object, JSON string, or TOML string) at the cursor or explicit offset. Types: u8/i8/u16/i16/u32/i32/u64/i64/f32/f64 (+le/be), bytes, ascii, utf8, cstr, utf16le, utf16be, padding, struct, array; field keys: name, type, count, count_field, repeat_until_eof, max_len, null_terminated, trim_nul, endian, endian_switch, offset (int|±N|{from_field,add?,base?:slice_start|struct_start|here|file_start}), restore_cursor, when, enum_ref, flags_ref, display, expect, struct_ref, fields, element, element_type.",
      "human_hint": "Apply a built-in template (--arg template=sqlite_header) or inline JSON/TOML schema (--args-json '{\"schema\": ...}') at any --offset.",
      "agent_hint": "Uses cursor_slice; pass exactly one of template or schema. Returns tabular fields[] plus bytes_remaining, next_offset, and tail_preview_* for iterative refinement.",
      "slice_policy": "cursor_slice",
      "inputSchema": {
        "type": "object",
        "properties": {
          "template": {
            "type": "string",
            "description": "Built-in template ID from list_templates (mutually exclusive with schema)."
          },
          "schema": {
            "type": ["object", "string"],
            "description": "Inline declarative StructSchema as a JSON object, JSON string, or TOML string (mutually exclusive with template)."
          },
          "endian": {
            "type": "string",
            "enum": ["le", "little", "be", "big"],
            "description": "Optional top-level byte-order override."
          },
          "max_rows": {
            "type": "integer",
            "minimum": 1,
            "maximum": 512,
            "description": "Maximum evaluated field rows to return (default 256, max 512)."
          }
        },
        "additionalProperties": false
      }
    },
    {
      "name": "validate_schema",
      "description": "Parse and statically validate a declarative JSON/TOML struct schema (cycles, depth, scope refs, enums/bitflags, display/expect types) without touching binary bytes. Types: u8/i8/u16/i16/u32/i32/u64/i64/f32/f64 (+le/be), bytes, ascii, utf8, cstr, utf16le, utf16be, padding, struct, array; field keys: name, type, count, count_field, repeat_until_eof, max_len, null_terminated, trim_nul, endian, endian_switch, offset (int|±N|{from_field,add?,base?:slice_start|struct_start|here|file_start}), restore_cursor, when, enum_ref, flags_ref, display, expect, struct_ref, fields, element, element_type.",
      "human_hint": "Check a custom JSON or TOML schema for errors before running apply_schema.",
      "agent_hint": "Stateless (no slot required); returns structured { valid, errors[] } diagnostics so schema typos or cycle/scope issues can be fixed in one turn.",
      "slice_policy": "none",
      "inputSchema": {
        "type": "object",
        "properties": {
          "schema": {
            "type": ["object", "string"],
            "description": "Declarative StructSchema as a JSON object, JSON string, or TOML string."
          }
        },
        "required": ["schema"],
        "additionalProperties": false
      }
    }
  ]
}"#;

/// Main C-ABI plugin type (`Send + Sync`, zero unsafe code outside SDK `export_plugin!`).
#[derive(Debug, Default)]
pub struct StructLensPlugin {
    viewport: StructLensViewportState,
}

impl HexingPlugin for StructLensPlugin {
    fn manifest() -> PluginManifestSpec {
        PluginManifestSpec {
            id: PLUGIN_ID,
            name: PLUGIN_NAME,
            description: PLUGIN_DESC,
            panes: STRUCT_LENS_PANES,
            mcp_tool_json_schema: MCP_TOOL_SCHEMA,
        }
    }

    fn calculate_cols(&self, _total_width: usize) -> usize {
        VIEW_COLS
    }

    fn align_to_row_start(&self, offset: u64, _cols: usize) -> u64 {
        offset
    }

    fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        self.viewport.transform(ctx)
    }

    fn line_count(&self) -> usize {
        self.viewport.line_count()
    }

    fn get_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.viewport.get_pane_line(pane_idx, line_idx)
    }

    fn get_agent_representation(&self) -> &str {
        self.viewport.get_agent_representation()
    }

    fn invoke_tool(&self, ctx: ToolContext<'_>) -> Result<String, String> {
        if ctx.args_json.len() > MAX_TOOL_ARGS_BYTES {
            return Err(format!(
                "tool arguments size ({} bytes) exceeds limit ({} bytes)",
                ctx.args_json.len(),
                MAX_TOOL_ARGS_BYTES
            ));
        }
        let args = parse_args_object(ctx.args_json)?;
        match ctx.tool_name {
            "list_templates" => handle_list_templates(ctx.bytes, ctx.offset, &args),
            "apply_schema" => handle_apply_schema(&ctx, &args),
            "validate_schema" => handle_validate_schema(&args),
            other => Err(format!(
                "unknown tool '{}' on '{}': expected list_templates, apply_schema, or validate_schema",
                clamp_display_text(other), PLUGIN_ID
            )),
        }
    }
}

export_plugin!(StructLensPlugin);

// ---------- Response DTOs (Pure-TOON Tabular Friendly) ----------

#[derive(Serialize)]
struct TemplateSummaryDto {
    id: &'static str,
    name: String,
    magic_hex: &'static str,
    field_count: usize,
    matches_slice: bool,
    description: String,
}

#[derive(Serialize)]
struct ListTemplatesResponse {
    slice_offset: String,
    slice_len: usize,
    template_count: usize,
    matched_templates: Vec<&'static str>,
    templates: Vec<TemplateSummaryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema_json: Option<String>,
}

#[derive(Serialize)]
struct ApplySchemaResponse {
    schema_name: String,
    endian: &'static str,
    slice_offset: String,
    bytes_available: usize,
    bytes_consumed: usize,
    bytes_remaining: usize,
    next_offset: String,
    tail_preview_hex: String,
    tail_preview_ascii: String,
    field_count: usize,
    valid_assertions: usize,
    failed_assertions: usize,
    parse_errors: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    fields: Vec<FieldDto>,
}

#[derive(Serialize)]
struct ValidateSchemaResponse {
    valid: bool,
    schema_name: String,
    endian: String,
    field_count: usize,
    struct_count: usize,
    enum_count: usize,
    bitflag_count: usize,
    errors: Vec<String>,
}

// ---------- Tool Handlers ----------

fn handle_list_templates(
    bytes: &[u8],
    offset: u64,
    args: &serde_json::Map<String, Value>,
) -> Result<String, String> {
    reject_unknown_keys(args, &["template_id"], "list_templates")?;
    let requested_id = parse_optional_string(args, "template_id")?;

    let mut schema_json = None;
    if let Some(id) = requested_id {
        let tpl = find_template(id).ok_or_else(|| {
            format!(
                "unknown template_id '{}': call list_templates without template_id to see available IDs",
                sanitize_single_line_text(id)
            )
        })?;
        schema_json = Some(tpl.compact_json.clone());
    }

    let all = builtin_templates();
    let mut matched = Vec::new();
    let mut summaries = Vec::with_capacity(all.len());
    for tpl in all {
        let is_match = !bytes.is_empty() && tpl.matches_slice(bytes, offset);
        if is_match {
            matched.push(tpl.id);
        }
        summaries.push(TemplateSummaryDto {
            id: tpl.id,
            name: sanitize_single_line_text(&tpl.schema.name),
            magic_hex: tpl.magic_hex,
            field_count: tpl.field_count,
            matches_slice: is_match,
            description: sanitize_single_line_text(
                tpl.schema.description.as_deref().unwrap_or(""),
            ),
        });
    }

    let resp = ListTemplatesResponse {
        slice_offset: format!("0x{:x}", offset),
        slice_len: bytes.len(),
        template_count: summaries.len(),
        matched_templates: matched,
        templates: summaries,
        schema_json,
    };
    serde_json::to_string(&resp).map_err(|e| format!("JSON serialization error: {}", e))
}

fn handle_apply_schema(
    ctx: &ToolContext<'_>,
    args: &serde_json::Map<String, Value>,
) -> Result<String, String> {
    reject_unknown_keys(
        args,
        &["template", "schema", "endian", "max_rows"],
        "apply_schema",
    )?;
    let template_arg = parse_optional_string(args, "template")?;
    let schema_arg = args.get("schema").filter(|v| !v.is_null());
    let endian_override = parse_optional_endian(args)?;
    let max_rows = parse_optional_usize(args, "max_rows", DEFAULT_MAX_ROWS, MIN_MAX_ROWS, MAX_EVAL_ROWS)?;

    let resolved = resolve_schema_source(template_arg, schema_arg)?;
    let schema_ref = resolved.as_ref();

    let eval = evaluate_schema_with_source(
        schema_ref,
        ctx.bytes,
        ctx.offset,
        endian_override,
        max_rows,
        ctx.source,
    );
    let fields: Vec<FieldDto> = eval.fields.iter().map(crate::eval::EvaluatedField::to_dto).collect();
    let resp = ApplySchemaResponse {
        schema_name: eval.schema_name,
        endian: eval.endian.as_str(),
        slice_offset: format!("0x{:x}", eval.slice_offset),
        bytes_available: eval.bytes_available,
        bytes_consumed: eval.bytes_consumed,
        bytes_remaining: eval.bytes_remaining,
        next_offset: format!("0x{:x}", eval.next_offset),
        tail_preview_hex: eval.tail_preview_hex,
        tail_preview_ascii: eval.tail_preview_ascii,
        field_count: fields.len(),
        valid_assertions: eval.valid_assertions,
        failed_assertions: eval.failed_assertions,
        parse_errors: eval.parse_errors,
        truncated: eval.truncated,
        warning: eval.warning.map(|w| sanitize_single_line_text(&w)),
        fields,
    };
    serde_json::to_string(&resp).map_err(|e| format!("JSON serialization error: {}", e))
}

fn handle_validate_schema(args: &serde_json::Map<String, Value>) -> Result<String, String> {
    reject_unknown_keys(args, &["schema"], "validate_schema")?;
    let Some(raw_val) = args.get("schema") else {
        return Err("validate_schema requires 'schema'".to_string());
    };
    let resp = match parse_schema_arg(raw_val) {
        Ok(parsed) => {
            let check = validate_schema(&parsed);
            ValidateSchemaResponse {
                valid: check.valid,
                schema_name: sanitize_single_line_text(&parsed.name),
                endian: parsed.endian.as_str().to_string(),
                field_count: check.total_fields,
                struct_count: parsed.structs.len(),
                enum_count: parsed.enums.len(),
                bitflag_count: parsed.bitflags.len(),
                errors: check.errors.iter().map(|e| clamp_display_text(e)).collect(),
            }
        }
        Err(parse_err) => ValidateSchemaResponse {
            valid: false,
            schema_name: String::new(),
            endian: String::new(),
            field_count: 0,
            struct_count: 0,
            enum_count: 0,
            bitflag_count: 0,
            errors: vec![clamp_display_text(&parse_err)],
        },
    };
    serde_json::to_string(&resp).map_err(|e| format!("JSON serialization error: {}", e))
}

// ---------- Argument Parsing Helpers ----------

fn parse_args_object(raw: &str) -> Result<serde_json::Map<String, Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::Map::new());
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| clamp_display_text(&format!("invalid JSON arguments: {}", e)))?;
    match val {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(serde_json::Map::new()),
        _ => Err("tool arguments must be a JSON object".to_string()),
    }
}

fn reject_unknown_keys(
    args: &serde_json::Map<String, Value>,
    allowed: &[&str],
    tool: &str,
) -> Result<(), String> {
    for k in args.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "tool '{}' received unexpected argument '{}'",
                tool,
                sanitize_single_line_text(k)
            ));
        }
    }
    Ok(())
}

fn parse_optional_string<'a>(
    args: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_str()
        .map(Some)
        .ok_or_else(|| format!("argument '{}' must be a string", key))
}

fn parse_optional_endian(args: &serde_json::Map<String, Value>) -> Result<Option<Endian>, String> {
    let Some(raw) = parse_optional_string(args, "endian")? else {
        return Ok(None);
    };
    Endian::parse(raw)
        .map(Some)
        .ok_or_else(|| {
            format!(
                "invalid endian '{}': expected le, little, be, or big",
                sanitize_single_line_text(raw)
            )
        })
}

fn parse_optional_usize(
    args: &serde_json::Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    if val.is_null() {
        return Ok(default);
    }
    let n = val
        .as_u64()
        .ok_or_else(|| format!("argument '{}' must be a non-negative integer", key))?;
    let n_usize = usize::try_from(n).map_err(|_| format!("argument '{}' out of range", key))?;
    if n_usize < min || n_usize > max {
        return Err(format!(
            "argument '{}' must be between {} and {} (got {})",
            key, min, max, n_usize
        ));
    }
    Ok(n_usize)
}

fn parse_schema_arg(val: &Value) -> Result<StructSchema, String> {
    let res = match val {
        Value::String(s) => parse_schema_str(s),
        Value::Object(_) => parse_schema_json_value(val),
        _ => Err("argument 'schema' must be a JSON object or a JSON/TOML string".to_string()),
    };
    res.map_err(|e| clamp_display_text(&e))
}

enum ResolvedSchema {
    Builtin(&'static StructSchema),
    Custom(StructSchema),
}

impl ResolvedSchema {
    fn as_ref(&self) -> &StructSchema {
        match self {
            Self::Builtin(s) => s,
            Self::Custom(s) => s,
        }
    }
}

fn resolve_schema_source(
    template_arg: Option<&str>,
    schema_arg: Option<&Value>,
) -> Result<ResolvedSchema, String> {
    match (template_arg, schema_arg) {
        (Some(_), Some(_)) => {
            Err("apply_schema accepts either 'template' or 'schema', not both".to_string())
        }
        (None, None) => Err("apply_schema requires either 'template' or 'schema'".to_string()),
        (Some(id), None) => {
            let tpl = find_template(id).ok_or_else(|| {
                format!(
                    "unknown template '{}': call list_templates to inspect built-in IDs",
                    sanitize_single_line_text(id)
                )
            })?;
            Ok(ResolvedSchema::Builtin(&tpl.schema))
        }
        (None, Some(raw_val)) => {
            let parsed = parse_schema_arg(raw_val)?;
            let check = validate_schema(&parsed);
            if !check.valid {
                let joined = check
                    .errors
                    .iter()
                    .map(|e| clamp_display_text(e))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(format!(
                    "invalid schema ({} error(s)): {}",
                    check.errors.len(),
                    joined
                ));
            }
            Ok(ResolvedSchema::Custom(parsed))
        }
    }
}
