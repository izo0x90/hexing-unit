//! Unified plugin tool schema parsing, argument sanitization, and typed invocation arguments.
//!
//! Parsed once from C-ABI plugin metadata and shared identically across CLI (`plugins`/`plugin`),
//! `--agent-help`, and MCP (`tools/list` / `tools/call`).

use std::path::PathBuf;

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
    pub required_args: Vec<String>,
    /// Plugin's own JSON Schema `inputSchema` (stripped of non-standard `human_hint`/`agent_hint`).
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

fn build_mcp_input_schema(plugin_schema: &serde_json::Value) -> serde_json::Value {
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
    if let Some(props_obj) = props.as_object_mut() {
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

    let mcp_input_schema = build_mcp_input_schema(&plugin_input_schema);
    Some(PluginToolSpec {
        plugin_id: plugin_id.to_string(),
        view_id: view_id.to_string(),
        tool_name: tool_name.to_string(),
        description,
        human_hint,
        agent_hint,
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

fn check_json_schema_type(expected_ty: &str, val: &serde_json::Value) -> bool {
    match expected_ty {
        "string" => val.is_string(),
        "integer" => val.is_i64() || val.is_u64(),
        "number" => val.is_number(),
        "boolean" => val.is_boolean(),
        "array" => val.is_array(),
        "object" => val.is_object(),
        "null" => val.is_null(),
        _ => true,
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
        let Some(expected_ty) = props
            .get(key)
            .and_then(|s| s.get("type"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        if !check_json_schema_type(expected_ty, val) {
            return Err(format!(
                "tool '{}' argument '{}' must have type '{}'",
                spec.tool_name, key, expected_ty
            ));
        }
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
            clean_map.remove(routing_key);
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

    if let Some(props) = plugin_props {
        validate_properties(spec, &clean_map, props)?;
    }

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
    }
    Ok(())
}
