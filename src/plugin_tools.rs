//! Unified plugin tool schema parsing, argument sanitization, and typed invocation arguments.
//!
//! Parsed once from C-ABI plugin metadata and shared identically across CLI (`plugins`/`plugin`),
//! `--agent-help`, and MCP (`tools/list` / `tools/call`).

use std::borrow::Cow;
use std::path::PathBuf;

use crate::abi::{
    FFIPaneMetadata, FFIPaneWidthKind, FFIPluginManifest, FFIPluginVTable, HEXING_ABI_VERSION,
};
use crate::config::{
    DEFAULT_CLI_PLUGIN_SLICE_BYTES, DEFAULT_MCP_MAX_READ_BYTES, HARD_MAX_MCP_READ_BYTES, PaneKind,
    PaneMetadata, PaneWidth,
};


/// Lightweight initial slice pre-read for `FileHead` tools when C-ABI v3 `FFIByteSource`
/// is attached and the caller did not specify an explicit `offset` or `length`.
const VTABLE_FN_SLOT_COUNT: usize = 12;

pub const DEFAULT_SOURCE_FILE_HEAD_PRE_READ_BYTES: usize = 64 * 1024;

/// Strongly-typed JSON object argument map passed to C-ABI plugin tool invocations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginToolArgs {
    map: serde_json::Map<String, serde_json::Value>,
}

impl PluginToolArgs {
    pub fn empty() -> Self {
        Self {
            map: serde_json::Map::new(),
        }
    }

    pub(crate) fn from_map(map: serde_json::Map<String, serde_json::Value>) -> Self {
        Self { map }
    }

    pub fn from_json_object_str(raw: &str) -> Result<Self, String> {
        let val: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid JSON arguments: {}", e))?;
        Self::from_json_value(&val)
    }

    pub fn insert_parsed_arg(&mut self, key: String, raw_value: &str) {
        let parsed = serde_json::from_str::<serde_json::Value>(raw_value)
            .unwrap_or_else(|_| serde_json::Value::String(raw_value.to_string()));
        self.map.insert(key, parsed);
    }

    pub(crate) fn from_json_value(value: &serde_json::Value) -> Result<Self, String> {
        match value {
            serde_json::Value::Object(map) => Ok(Self { map: map.clone() }),
            serde_json::Value::Null => Ok(Self::empty()),
            _ => Err("plugin tool expects a JSON object of arguments".to_string()),
        }
    }

    pub fn as_map(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.map
    }

    pub fn into_map(self) -> serde_json::Map<String, serde_json::Value> {
        self.map
    }

    pub fn to_json_string(&self) -> Result<String, String> {
        serde_json::to_string(&self.map)
            .map_err(|e| format!("failed to serialize plugin arguments: {}", e))
    }
}

/// Default byte-slice policy used by MCP when a plugin tool is invoked without explicit
/// `offset` or `length` arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PluginSlicePolicy {
    /// Pass the slot's active viewport bytes around the current cursor (default).
    #[default]
    Viewport,
    /// Read a bounded file-head slice `[0, min(file_size, plugin_slice_ceiling))` for full
    /// header/section/entropy/strings analysis without requiring explicit `offset`/`length`.
    FileHead,
    /// Read a bounded byte slice anchored strictly at the target slot's `cursor_offset`
    /// (`slice.offset == cursor_offset`), preventing viewport-start misalignment on
    /// instruction or struct decoders.
    CursorSlice,
    /// Stateless tool requiring no open file or byte slice (e.g. schema validator / template list).
    None,
}

impl PluginSlicePolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "viewport" => Some(Self::Viewport),
            "file_head" => Some(Self::FileHead),
            "cursor_slice" => Some(Self::CursorSlice),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Unified plugin tool specification parsed once from a plugin's C-ABI JSON metadata.
/// Drives CLI `plugins`/`plugin`, `--agent-help`, and MCP `tools/list` + `tools/call`.
#[derive(Debug, Clone)]
pub struct PluginToolSpec {
    pub plugin_id: String,
    pub view_id: String,
    pub tool_name: String,
    pub description: String,
    pub human_hint: Option<String>,
    pub agent_hint: Option<String>,
    pub slice_policy: PluginSlicePolicy,
    pub required_args: Vec<String>,
    /// Plugin's own JSON Schema `inputSchema` (stripped of non-standard host hints).
    pub plugin_input_schema: serde_json::Value,
    /// Host-exported MCP `inputSchema` with optional `slot_id`/`offset`/`length` merged
    /// (without colliding with plugin-defined parameters).
    pub mcp_input_schema: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLoadWarning {
    pub path: PathBuf,
    pub message: String,
}

fn strip_hint_fields(schema: &mut serde_json::Value) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    obj.remove("human_hint");
    obj.remove("agent_hint");
    obj.remove("slice_policy");
    let Some(props) = obj.get_mut("properties").and_then(|v| v.as_object_mut()) else {
        return;
    };
    for prop_val in props.values_mut() {
        if let Some(prop_obj) = prop_val.as_object_mut() {
            prop_obj.remove("human_hint");
            prop_obj.remove("agent_hint");
        }
    }
}

fn build_mcp_input_schema(
    plugin_schema: &serde_json::Value,
    policy: PluginSlicePolicy,
) -> serde_json::Value {
    let mut merged = if plugin_schema.is_object() {
        plugin_schema.clone()
    } else {
        serde_json::json!({ "type": "object", "properties": {} })
    };
    let Some(obj) = merged.as_object_mut() else {
        return merged;
    };
    obj.entry("type".to_string())
        .or_insert_with(|| serde_json::Value::String("object".to_string()));
    let props = obj
        .entry("properties".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if policy != PluginSlicePolicy::None
        && let Some(props_obj) = props.as_object_mut()
    {
        props_obj.entry("slot_id".to_string()).or_insert_with(|| {
            serde_json::json!({
                "type": ["string", "integer"],
                "description": "Optional target slot_id (e.g. 's1' or 1; defaults to Focus Slot)"
            })
        });
        props_obj.entry("offset".to_string()).or_insert_with(|| {
            serde_json::json!({
                "type": ["integer", "string"],
                "description": "Optional starting byte offset for explicit slice invocation (integer or 0xHEX/size string)"
            })
        });
        props_obj.entry("length".to_string()).or_insert_with(|| {
            serde_json::json!({
                "type": ["integer", "string"],
                "description": "Optional byte length for explicit slice invocation (capped at max_read_bytes)"
            })
        });
    }
    merged
}

fn parse_single_tool_spec(
    plugin_id: &str,
    view_id: &str,
    entry: &serde_json::Value,
) -> Option<PluginToolSpec> {
    let obj = entry.as_object()?;
    let tool_name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?;
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let human_hint = obj
        .get("human_hint")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let agent_hint = obj
        .get("agent_hint")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let slice_policy = obj
        .get("slice_policy")
        .and_then(|v| v.as_str())
        .and_then(PluginSlicePolicy::parse)
        .unwrap_or_default();

    let mut plugin_input_schema = obj
        .get("inputSchema")
        .or_else(|| obj.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({ "type": "object", "properties": {} }));
    strip_hint_fields(&mut plugin_input_schema);

    let required_args = plugin_input_schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mcp_input_schema = build_mcp_input_schema(&plugin_input_schema, slice_policy);
    Some(PluginToolSpec {
        plugin_id: plugin_id.to_string(),
        view_id: view_id.to_string(),
        tool_name: tool_name.to_string(),
        description,
        human_hint,
        agent_hint,
        slice_policy,
        required_args,
        plugin_input_schema,
        mcp_input_schema,
    })
}

/// Parses a plugin's C-ABI JSON tool schema string into canonical [`PluginToolSpec`] entries.
/// Supports both `{"tools": [...]}` and top-level `[...]` plugin schemas.
pub fn parse_plugin_tool_specs(
    plugin_id: &str,
    view_id: &str,
    schema_json: &str,
) -> Vec<PluginToolSpec> {
    let trimmed = schema_json.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let tool_entries = if let Some(arr) = val.as_array() {
        arr
    } else if let Some(arr) = val.get("tools").and_then(|v| v.as_array()) {
        arr
    } else {
        return Vec::new();
    };

    tool_entries
        .iter()
        .filter_map(|entry| parse_single_tool_spec(plugin_id, view_id, entry))
        .collect()
}

fn json_value_to_i128(v: &serde_json::Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
}

fn check_numeric_bounds(
    tool_name: &str,
    key: &str,
    val: &serde_json::Value,
    schema: &serde_json::Value,
) -> Result<(), String> {
    if let Some(min_node) = schema.get("minimum") {
        let too_small = match (json_value_to_i128(val), json_value_to_i128(min_node)) {
            (Some(v), Some(m)) => v < m,
            _ => match (val.as_f64(), min_node.as_f64()) {
                (Some(v), Some(m)) => v.partial_cmp(&m).is_none_or(std::cmp::Ordering::is_lt),
                _ => false,
            },
        };
        if too_small {
            return Err(format!(
                "tool '{}' argument '{}' ({}) must be >= {}",
                tool_name, key, val, min_node
            ));
        }
    }
    if let Some(max_node) = schema.get("maximum") {
        let too_large = match (json_value_to_i128(val), json_value_to_i128(max_node)) {
            (Some(v), Some(m)) => v > m,
            _ => match (val.as_f64(), max_node.as_f64()) {
                (Some(v), Some(m)) => v.partial_cmp(&m).is_none_or(std::cmp::Ordering::is_gt),
                _ => false,
            },
        };
        if too_large {
            return Err(format!(
                "tool '{}' argument '{}' ({}) must be <= {}",
                tool_name, key, val, max_node
            ));
        }
    }
    Ok(())
}

fn validate_single_property(
    tool_name: &str,
    key: &str,
    val: &serde_json::Value,
    schema: &serde_json::Value,
) -> Result<(), String> {
    if let Some(type_val) = schema.get("type") {
        let type_ok = match type_val {
            serde_json::Value::String(ty) => check_json_schema_type(ty, val),
            serde_json::Value::Array(tys) => tys
                .iter()
                .filter_map(|v| v.as_str())
                .any(|ty| check_json_schema_type(ty, val)),
            _ => false,
        };
        if !type_ok {
            return Err(format!(
                "tool '{}' argument '{}' failed JSON Schema type check ({})",
                tool_name, key, type_val
            ));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(|v| v.as_array())
        && !allowed.iter().any(|candidate| candidate == val)
    {
        return Err(format!(
            "tool '{}' argument '{}' must be one of {:?}",
            tool_name, key, allowed
        ));
    }
    if val.is_number() {
        check_numeric_bounds(tool_name, key, val, schema)?;
    }
    Ok(())
}

fn check_json_schema_type(expected_ty: &str, val: &serde_json::Value) -> bool {
    match expected_ty {
        "string" => val.is_string(),
        "integer" => val.is_i64() || val.is_u64(),
        "number" => val.is_number(),
        "boolean" => val.is_boolean(),
        "array" => val.is_array(),
        "object" => val.is_object(),
        "null" => val.is_null(),
        _ => false,
    }
}

fn validate_properties(
    spec: &PluginToolSpec,
    clean_map: &serde_json::Map<String, serde_json::Value>,
    props: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let forbid_extra = spec
        .plugin_input_schema
        .get("additionalProperties")
        .and_then(|v| v.as_bool())
        == Some(false);
    if forbid_extra {
        for key in clean_map.keys() {
            if !props.contains_key(key) {
                return Err(format!(
                    "tool '{}' received unexpected argument '{}'",
                    spec.tool_name, key
                ));
            }
        }
    }
    for (key, val) in clean_map {
        let Some(prop_schema) = props.get(key) else {
            continue;
        };
        validate_single_property(&spec.tool_name, key, val, prop_schema)?;
    }
    Ok(())
}

/// Validates arguments against a [`PluginToolSpec`] before C-ABI FFI dispatch.
///
/// - Strips host-only routing keys (`slot_id`, plus `offset`/`length` when not declared
///   in the plugin's own schema properties) so `additionalProperties: false` never falsely
///   rejects MCP calls.
/// - Strictly validates JSON Schema `"integer"` via `is_i64() || is_u64()` (rejects floats).
pub fn validate_plugin_tool_args(
    spec: &PluginToolSpec,
    args: &PluginToolArgs,
) -> Result<PluginToolArgs, String> {
    let mut clean_map = args.as_map().clone();
    let plugin_props = spec
        .plugin_input_schema
        .get("properties")
        .and_then(|v| v.as_object());

    for routing_key in ["slot_id", "offset", "length"] {
        let declared = plugin_props
            .map(|p| p.contains_key(routing_key))
            .unwrap_or(false);
        if !declared {
            if spec.slice_policy == PluginSlicePolicy::None {
                if clean_map.contains_key(routing_key) {
                    return Err(format!(
                        "stateless tool '{}' does not accept host routing argument '{}'",
                        spec.tool_name, routing_key
                    ));
                }
            } else {
                clean_map.remove(routing_key);
            }
        }
    }

    for req in &spec.required_args {
        if !clean_map.contains_key(req) {
            return Err(format!(
                "tool '{}' missing required argument '{}'",
                spec.tool_name, req
            ));
        }
    }

    let empty_props = serde_json::Map::new();
    validate_properties(spec, &clean_map, plugin_props.unwrap_or(&empty_props))?;

    Ok(PluginToolArgs::from_map(clean_map))
}

pub(crate) fn is_dynamic_library(path: &std::path::Path) -> bool {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    matches!(ext, "dylib" | "so" | "dll")
}

/// Validates a plugin's `mcp_tool_json_schema` on load.
/// Accepts empty/whitespace, `{}`, a JSON array of tool objects with non-empty `name`,
/// or a JSON object containing a `tools` array of such tool objects.
pub fn validate_mcp_tool_schema(raw_schema: &str) -> crate::Result<()> {
    let trimmed = raw_schema.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(());
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
        crate::Error::InvalidOperation(format!("Invalid plugin mcp_tool_json_schema JSON: {}", e))
    })?;
    let entries = match &parsed {
        serde_json::Value::Array(arr) => arr.as_slice(),
        serde_json::Value::Object(map) => match map.get("tools") {
            Some(serde_json::Value::Array(arr)) => arr.as_slice(),
            None if map.is_empty() => &[],
            _ => {
                return Err(crate::Error::InvalidOperation(
                    "Plugin mcp_tool_json_schema object must contain a 'tools' array".into(),
                ));
            }
        },
        _ => {
            return Err(crate::Error::InvalidOperation(
                "Plugin mcp_tool_json_schema must be a JSON array or object".into(),
            ));
        }
    };
    for entry in entries {
        let valid_name = entry
            .get("name")
            .and_then(|v| v.as_str())
            .map(|n| !n.is_empty())
            .unwrap_or(false);
        if !valid_name {
            return Err(crate::Error::InvalidOperation(
                "Plugin tool schema entry missing non-empty string 'name'".into(),
            ));
        }
        if let Some(policy_val) = entry.get("slice_policy") {
            let valid_policy = policy_val
                .as_str()
                .and_then(PluginSlicePolicy::parse)
                .is_some();
            if !valid_policy {
                return Err(crate::Error::InvalidOperation(format!(
                    "Invalid plugin tool slice_policy {}: expected 'viewport', 'file_head', 'cursor_slice', or 'none'",
                    policy_val
                )));
            }
        }
        let nested_schema = entry.get("inputSchema").or_else(|| entry.get("input_schema"));
        if nested_schema.and_then(|v| v.get("slice_policy")).is_some() {
            return Err(crate::Error::InvalidOperation(
                "Plugin tool 'slice_policy' must be declared on the tool entry, not inside inputSchema".into(),
            ));
        }
    }
    Ok(())
}

/// Canonical Single Source of Truth for plugin tool `(default_len, ceiling)` bounds across
/// CLI (`plugin`, `dump --view`) and MCP (`Viewport`, `FileHead`).
///
/// Strictly honors explicit operator caps lower than `DEFAULT_MCP_MAX_READ_BYTES` while
/// allowing default `FileHead` / CLI triage tools to inspect up to `1 MiB` by default and
/// clamping all ceilings to `HARD_MAX_MCP_READ_BYTES` (16 MiB).
pub fn resolve_plugin_slice_bounds(
    configured_max_read_bytes: usize,
    policy: PluginSlicePolicy,
) -> (usize, usize) {
    let clamped_cfg = configured_max_read_bytes.clamp(1, HARD_MAX_MCP_READ_BYTES);
    match policy {
        PluginSlicePolicy::None => (0, 0),
        PluginSlicePolicy::Viewport => (clamped_cfg, clamped_cfg),
        PluginSlicePolicy::CursorSlice => (DEFAULT_MCP_MAX_READ_BYTES.min(clamped_cfg), clamped_cfg),
        PluginSlicePolicy::FileHead => {
            let ceiling = if clamped_cfg == DEFAULT_MCP_MAX_READ_BYTES {
                DEFAULT_CLI_PLUGIN_SLICE_BYTES.min(HARD_MAX_MCP_READ_BYTES)
            } else {
                clamped_cfg
            };
            let default_len = DEFAULT_CLI_PLUGIN_SLICE_BYTES.min(ceiling);
            (default_len, ceiling)
        }
    }
}

/// Returns `true` when `spec` declares `key` as a plugin-native property in `inputSchema`.
pub fn plugin_declares_property(spec: &PluginToolSpec, key: &str) -> bool {
    spec.plugin_input_schema
        .get("properties")
        .and_then(|v| v.as_object())
        .is_some_and(|props| props.contains_key(key))
}

/// Returns `true` when `spec` declares `key` with JSON Schema type strictly `"string"`.
pub fn plugin_property_is_strict_string(spec: &PluginToolSpec, key: &str) -> bool {
    spec.plugin_input_schema
        .get("properties")
        .and_then(|v| v.as_object())
        .and_then(|props| props.get(key))
        .and_then(|prop| prop.get("type"))
        .and_then(|ty| ty.as_str())
        == Some("string")
}

pub(crate) fn compute_plugin_pane_widths(panes: &[PaneMetadata], total_char_width: usize) -> Vec<usize> {
    if panes.is_empty() {
        return Vec::new();
    }
    let avail = total_char_width.saturating_sub(panes.len().saturating_add(1));
    if avail == 0 {
        return vec![0; panes.len()];
    }
    let (fixed_sum, prop_count, prop_weight_sum) = summarize_pane_weights(panes);
    let prop_reserve = if avail >= panes.len() { prop_count } else { 0 };
    let fixed_budget = avail.saturating_sub(prop_reserve);
    let mut widths = Vec::with_capacity(panes.len());
    let mut fixed_used = 0usize;
    for pane in panes {
        match pane.suggested_width {
            PaneWidth::Fixed(w) => {
                let scaled = if fixed_sum > fixed_budget && fixed_sum > 0 {
                    w.saturating_mul(fixed_budget) / fixed_sum
                } else {
                    w
                };
                fixed_used = fixed_used.saturating_add(scaled);
                widths.push(scaled);
            }
            PaneWidth::Proportional(_) => widths.push(0),
        }
    }
    distribute_proportional_widths(panes, &mut widths, avail.saturating_sub(fixed_used), prop_weight_sum);
    widths
}

fn summarize_pane_weights(panes: &[PaneMetadata]) -> (usize, usize, usize) {
    let mut fixed_sum = 0usize;
    let mut prop_count = 0usize;
    let mut prop_weight_sum = 0usize;
    for pane in panes {
        match pane.suggested_width {
            PaneWidth::Fixed(w) => fixed_sum = fixed_sum.saturating_add(w),
            PaneWidth::Proportional(w) => {
                prop_count = prop_count.saturating_add(1);
                prop_weight_sum = prop_weight_sum.saturating_add((w as usize).max(1));
            }
        }
    }
    (fixed_sum, prop_count, prop_weight_sum)
}

fn distribute_proportional_widths(
    panes: &[PaneMetadata],
    widths: &mut [usize],
    remaining: usize,
    prop_weight_sum: usize,
) {
    let mut prop_used = 0usize;
    let mut last_prop_idx = None;
    for (idx, pane) in panes.iter().enumerate() {
        if let PaneWidth::Proportional(w) = pane.suggested_width {
            let share = remaining.saturating_mul((w as usize).max(1)) / prop_weight_sum.max(1);
            widths[idx] = share;
            prop_used = prop_used.saturating_add(share);
            last_prop_idx = Some(idx);
        }
    }
    if let Some(idx) = last_prop_idx {
        widths[idx] = widths[idx].saturating_add(remaining.saturating_sub(prop_used));
    }
}

pub(crate) unsafe fn validate_and_read_vtable(raw_ptr: *const FFIPluginVTable) -> crate::Result<FFIPluginVTable> {
    if raw_ptr.is_null() || !raw_ptr.is_aligned() {
        return Err(crate::Error::InvalidOperation(
            "Null or misaligned VTable pointer".into(),
        ));
    }
    let abi_version = unsafe { *(raw_ptr as *const u32) };
    if abi_version != HEXING_ABI_VERSION {
        return Err(crate::Error::InvalidOperation(format!(
            "ABI version mismatch: expected {}, got {}",
            HEXING_ABI_VERSION, abi_version
        )));
    }
    let fn_ptrs: [(*const usize, &str); VTABLE_FN_SLOT_COUNT] = unsafe {
        [
            (std::ptr::addr_of!((*raw_ptr).manifest).cast(), "manifest"),
            (std::ptr::addr_of!((*raw_ptr).create).cast(), "create"),
            (std::ptr::addr_of!((*raw_ptr).destroy).cast(), "destroy"),
            (std::ptr::addr_of!((*raw_ptr).calculate_cols).cast(), "calculate_cols"),
            (std::ptr::addr_of!((*raw_ptr).align_to_row_start).cast(), "align_to_row_start"),
            (std::ptr::addr_of!((*raw_ptr).offset_to_local_coords).cast(), "offset_to_local_coords"),
            (std::ptr::addr_of!((*raw_ptr).transform).cast(), "transform"),
            (std::ptr::addr_of!((*raw_ptr).line_count).cast(), "line_count"),
            (std::ptr::addr_of!((*raw_ptr).get_pane_line).cast(), "get_pane_line"),
            (std::ptr::addr_of!((*raw_ptr).get_agent_representation).cast(), "get_agent_representation"),
            (std::ptr::addr_of!((*raw_ptr).invoke_tool).cast(), "invoke_tool"),
            (std::ptr::addr_of!((*raw_ptr).free_slice).cast(), "free_slice"),
        ]
    };
    for (slot_ptr, name) in fn_ptrs {
        if unsafe { slot_ptr.read() } == 0 {
            return Err(crate::Error::InvalidOperation(format!(
                "VTable function pointer '{}' is NULL",
                name
            )));
        }
    }
    Ok(unsafe { *raw_ptr })
}

pub(crate) unsafe fn extract_manifest_metadata(
    manifest: &FFIPluginManifest,
) -> crate::Result<(String, String, String, String)> {
    let id = unsafe { manifest.plugin_id.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_id".into()))?
        .trim()
        .to_string();
    if id.is_empty() {
        return Err(crate::Error::InvalidOperation("Empty plugin_id in manifest".into()));
    }
    let name = unsafe { manifest.plugin_name.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_name".into()))?
        .to_string();
    let description = unsafe { manifest.plugin_description.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_description".into()))?
        .to_string();
    let schema = unsafe { manifest.mcp_tool_json_schema.as_str() }
        .unwrap_or("{}")
        .to_string();
    validate_mcp_tool_schema(&schema)?;
    Ok((id, name, description, schema))
}

pub(crate) unsafe fn extract_manifest_panes(manifest: &FFIPluginManifest) -> crate::Result<Vec<PaneMetadata>> {
    if manifest.panes_len > crate::config::TOON_MAX_VIEWPORT_PANES as u64 {
        return Err(crate::Error::InvalidOperation(format!(
            "Plugin manifest pane count {} exceeds cap {}",
            manifest.panes_len,
            crate::config::TOON_MAX_VIEWPORT_PANES
        )));
    }
    let ffi_panes = unsafe {
        hexing_plugin_sdk::ownership::ffi_raw_slice(manifest.panes_ptr, manifest.panes_len)
    }
    .map_err(|_| crate::Error::InvalidOperation("Invalid or misaligned manifest panes slice".into()))?;
    let mut panes = Vec::with_capacity(ffi_panes.len());
    for p in ffi_panes {
        if let Some(pm) = unsafe { ffi_pane_to_pane_metadata(p) } {
            panes.push(pm);
        }
    }
    Ok(panes)
}

pub(crate) unsafe fn ffi_pane_to_pane_metadata(p: &FFIPaneMetadata) -> Option<PaneMetadata> {
    let id_str = unsafe { p.id.as_str() }.ok()?;
    let header_str = unsafe { p.header.as_str() }.ok()?;
    let width = if p.width_kind == FFIPaneWidthKind::FIXED || p.width_kind == FFIPaneWidthKind::Fixed {
        let clamped = usize::try_from(p.width_value)
            .unwrap_or(u16::MAX as usize)
            .min(u16::MAX as usize);
        PaneWidth::Fixed(clamped)
    } else {
        let clamped = u16::try_from(p.width_value).unwrap_or(u16::MAX);
        PaneWidth::Proportional(clamped)
    };
    let kind = if p.kind == 0 {
        PaneKind::Header
    } else {
        PaneKind::Content
    };
    Some(PaneMetadata {
        id: Cow::Owned(id_str.to_string()),
        header: Cow::Owned(header_str.to_string()),
        suggested_width: width,
        kind,
        worst_case_chars_per_row: |cols| cols * crate::config::layout_consts::WORST_CASE_CHARS_PER_ROW_MULT,
    })
}

pub fn load_plugin_manifest(
    path: &std::path::Path,
) -> crate::Result<(crate::plugin::PluginDescriptor, crate::abi::FFIPluginVTable, std::sync::Arc<libloading::Library>)> {
    let lib_raw = unsafe { libloading::Library::new(path) }.map_err(|e| {
        crate::Error::InvalidOperation(format!("Failed to load library {:?}: {}", path, e))
    })?;
    let lib = std::sync::Arc::new(lib_raw);

    let vtable_symbol: libloading::Symbol<*const crate::abi::FFIPluginVTable> = unsafe {
        lib.get(b"HEXING_PLUGIN_VTABLE\0").map_err(|e| {
            crate::Error::InvalidOperation(format!("VTable symbol not found in {:?}: {}", path, e))
        })?
    };

    let vtable = unsafe { validate_and_read_vtable(*vtable_symbol) }?;

    let mut manifest = crate::abi::FFIPluginManifest {
        plugin_id: crate::abi::FFISlice::empty(),
        plugin_name: crate::abi::FFISlice::empty(),
        plugin_description: crate::abi::FFISlice::empty(),
        panes_ptr: std::ptr::null(),
        panes_len: 0,
        mcp_tool_json_schema: crate::abi::FFISlice::empty(),
    };

    let status = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (vtable.manifest)(&mut manifest) }))
        .unwrap_or(crate::abi::FFIStatus::PANIC);

    if status != crate::abi::FFIStatus::OK {
        return Err(crate::Error::InvalidOperation(format!(
            "Manifest function failed with status {:?}",
            status
        )));
    }

    let (id, name, description, schema) = unsafe { extract_manifest_metadata(&manifest) }?;
    let panes = unsafe { extract_manifest_panes(&manifest) }?;

    let descriptor = crate::plugin::PluginDescriptor {
        id,
        name,
        description,
        file_path: path.to_path_buf(),
        mcp_tool_json_schema: schema,
        panes,
        is_builtin: false,
    };

    Ok((descriptor, vtable, lib))
}

