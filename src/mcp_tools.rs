//! Core Phase 4B MCP tool handlers (`slot_info`, `list_workspace_files`, `read_bytes`)
//! and always-visible dynamic plugin tool discovery & dispatch on [`McpServer`].

use std::path::PathBuf;

use crate::app_config::WorkspaceConfig;
use crate::config::{
    CLI_ASCII_PRINTABLE_MAX, CLI_ASCII_PRINTABLE_MIN,
};
use crate::mcp::{sanitize_plugin_id, McpError, McpServer};
use crate::mcp_schemas::{
    format_mcp_tool_result, format_mcp_value_result, is_core_tool_name, parse_optional_bool,
    parse_optional_offset_or_size, parse_optional_slot_id, parse_optional_str, parse_optional_u64,
};
use crate::mcp_toon::{
    encode_dto_toon, EmptyFileInfoDto, OriginDto, PinDto, ReadBytesDto, SlotInfoDto,
    WorkspaceFileRowDto, WorkspaceFilesDto,
};
use crate::plugin::{PluginSlicePolicy, PluginToolArgs, PluginToolSpec};
use crate::toon::encode_hex_lower;
use crate::workspace_walk::{fuzzy_filter_entries, WorkspaceWalker};

fn ascii_preview(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (CLI_ASCII_PRINTABLE_MIN..=CLI_ASCII_PRINTABLE_MAX).contains(&b) {
            out.push(b as char);
        } else {
            out.push('.');
        }
    }
    out
}

fn canonical_mcp_plugin_tool_name(spec: &PluginToolSpec) -> String {
    format!(
        "{}__{}",
        sanitize_plugin_id(&spec.plugin_id),
        sanitize_plugin_id(&spec.tool_name)
    )
}

impl McpServer {
    fn build_empty_file_info_dto(&self, workspace_root: String, status: String) -> EmptyFileInfoDto {
        let active_view = self.engine.transformer.id().to_string();
        EmptyFileInfoDto {
            file_open: false,
            slot_id: None,
            focused: false,
            backing: None,
            stale: false,
            is_derived: false,
            ram_bytes: 0,
            pinned_bytes: 0,
            pins: Vec::new(),
            file_path: None,
            workspace_root,
            file_size: None,
            view_id: active_view.clone(),
            active_view,
            cursor_offset: self.engine.cursor_offset,
            viewport_start: None,
            viewport_end: None,
            buffer_capacity: self.engine.retained_capacity,
            status,
        }
    }

    fn build_open_slot_info_dto(
        summary: crate::slots::SlotMetadata,
        workspace_root: String,
        viewport_start: u64,
        viewport_end: u64,
        buffer_capacity: usize,
        status: String,
    ) -> SlotInfoDto {
        let pins = summary
            .pins
            .iter()
            .map(|p| PinDto {
                pin_id: p.id.to_string(),
                offset: p.offset,
                len: p.len,
                label: p.label.clone(),
                stale: p.stale,
            })
            .collect();
        let origin = summary.origin.as_ref().map(|o| OriginDto {
            producer: o.producer.clone(),
            source_slot: o.source_slot.map(|s| s.to_string()),
            source_start: o.source_range.map(|r| r.start),
            source_end: o.source_range.and_then(|r| r.end),
        });
        SlotInfoDto {
            file_open: true,
            slot_id: summary.id.to_string(),
            focused: summary.focused,
            backing: summary.backing.as_str().to_string(),
            stale: summary.stale,
            is_derived: summary.is_derived,
            ram_bytes: summary.ram_bytes,
            pinned_bytes: summary.pinned_bytes,
            pins,
            file_path: summary.path.display().to_string(),
            workspace_root,
            file_size: summary.file_size,
            view_id: summary.view_id.clone(),
            active_view: summary.view_id,
            cursor_offset: summary.cursor_offset,
            viewport_start,
            viewport_end,
            buffer_capacity,
            status,
            origin,
        }
    }

    /// Builds the typed Pure-TOON response shared by both `slot_info` and `file_info`.
    pub(crate) fn build_slot_info_response(
        &mut self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(args)?;
        self.engine.sync_focus_slot_metadata();
        let status_str = self.engine.status().to_string();
        let workspace_root = self.engine.workspace_root.display().to_string();
        let include_structured = self.supports_structured_content();

        if slot_id.is_none() && self.engine.slots.focus_id().is_none() {
            let dto = self.build_empty_file_info_dto(workspace_root, status_str);
            return Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured));
        }

        let is_focus = slot_id.is_none() || slot_id == self.engine.slots.focus_id();
        let slot = self
            .engine
            .slots
            .resolve_target_mut(slot_id)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        let _ = slot.check_freshness();
        let summary = slot.summary(is_focus);
        let dto = Self::build_open_slot_info_dto(
            summary,
            workspace_root,
            slot.view.viewport_start_offset(),
            slot.view.viewport_end_offset(),
            slot.view.buffer_capacity(),
            status_str,
        );
        Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
    }

    pub(crate) fn tool_slot_info(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        self.build_slot_info_response(&args)
    }

    pub(crate) fn tool_read_bytes(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let slot_id = parse_optional_slot_id(&args)?;
        let offset = parse_optional_offset_or_size(&args, "offset")?.unwrap_or(0);
        let default_len = self.mcp_config.default_read_bytes;
        let max_len = self.mcp_config.max_read_bytes;
        let length = match parse_optional_offset_or_size(&args, "length")? {
            Some(v) => usize::try_from(v).map_err(|_| {
                McpError::InvalidArgs(format!(
                    "Parameter 'length' {} exceeds maximum {}",
                    v, max_len
                ))
            })?,
            None => default_len,
        };
        if length > max_len {
            return Err(McpError::InvalidArgs(format!(
                "Requested length {} exceeds max_read_bytes limit {}",
                length, max_len
            )));
        }

        let read = self
            .engine
            .read_slot_slice(slot_id, offset, length, max_len)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let dto = ReadBytesDto {
            slot_id: read.slot_id.to_string(),
            offset: read.offset,
            length: read.bytes.len(),
            file_size: read.file_size,
            eof: read.eof,
            stale: read.stale,
            hex: encode_hex_lower(&read.bytes),
            ascii: ascii_preview(&read.bytes),
        };
        let include_structured = self.supports_structured_content();
        Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
    }

    pub(crate) fn tool_list_workspace_files(
        &mut self,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let subpath = parse_optional_str(&args, "path")?;
        let query = parse_optional_str(&args, "query")?.unwrap_or("");
        let base_cfg = self.engine.workspace_walker.config();
        let include_hidden =
            parse_optional_bool(&args, "include_hidden")?.unwrap_or(base_cfg.include_hidden);
        let respect_gitignore =
            parse_optional_bool(&args, "respect_gitignore")?.unwrap_or(base_cfg.respect_gitignore);
        let sniff_binary = parse_optional_bool(&args, "sniff_binary")?.unwrap_or(false);
        let max_entries = parse_optional_u64(&args, "max_entries")?
            .map(|v| (v as usize).min(self.mcp_config.max_list_files).max(1))
            .unwrap_or(self.mcp_config.max_list_files);
        let max_depth = parse_optional_u64(&args, "max_depth")?
            .map(|v| (v as usize).min(self.mcp_config.workspace_max_depth).max(1))
            .unwrap_or(self.mcp_config.workspace_max_depth);
        let walk_max_entries = if query.trim().is_empty() {
            max_entries
        } else {
            self.mcp_config.max_list_files.max(max_entries)
        };

        let start_dir = self.resolve_workspace_list_dir(subpath)?;
        let walk_cfg = WorkspaceConfig {
            max_entries: walk_max_entries,
            max_depth,
            include_hidden,
            respect_gitignore,
        };
        let walker = WorkspaceWalker::new(self.engine.workspace_root.clone(), walk_cfg);
        let walk_res = walker
            .walk(&start_dir, sniff_binary)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;

        let filtered = fuzzy_filter_entries(&walk_res.entries, query, max_entries);
        let files = filtered
            .into_iter()
            .map(|e| WorkspaceFileRowDto {
                path: e.relative_path.clone(),
                size_bytes: e.size_bytes,
                is_binary: e.is_binary,
            })
            .collect::<Vec<_>>();
        let dto = WorkspaceFilesDto {
            workspace_root: walk_res.workspace_root.display().to_string(),
            count: files.len(),
            truncated: walk_res.truncated,
            files,
        };
        let include_structured = self.supports_structured_content();
        Ok(encode_dto_toon(&dto, &mut self.toon_buf, include_structured))
    }

    fn resolve_workspace_list_dir(&self, subpath: Option<&str>) -> Result<PathBuf, McpError> {
        let Some(raw) = subpath.filter(|s| !s.trim().is_empty()) else {
            return Ok(self.engine.workspace_root.clone());
        };
        let candidate = PathBuf::from(raw);
        let full = if candidate.is_absolute() {
            candidate
        } else {
            self.engine.workspace_root.join(candidate)
        };
        self.engine
            .validate_path_within_workspace(&full)
            .map_err(|e| McpError::InvalidArgs(e.to_string()))
    }

    /// Returns MCP tool schemas for EVERY loaded dynamic plugin across all views
    /// (always visible in `tools/list`, skipping any core-tool name collisions).
    pub(crate) fn always_visible_plugin_tool_schemas(&self) -> Vec<serde_json::Value> {
        let specs = self.plugin_manager.all_plugin_tool_specs();
        let mut schemas = Vec::with_capacity(specs.len());
        for spec in specs {
            let mcp_name = canonical_mcp_plugin_tool_name(&spec);
            if is_core_tool_name(&mcp_name) {
                continue;
            }
            let desc = match spec.agent_hint.as_deref() {
                Some(hint) if !hint.is_empty() => format!("{} ({})", spec.description, hint),
                _ => spec.description.clone(),
            };
            schemas.push(serde_json::json!({
                "name": mcp_name,
                "description": desc,
                "inputSchema": spec.mcp_input_schema,
            }));
        }
        schemas
    }

    /// Invokes any loaded dynamic plugin tool by its canonical MCP name without
    /// requiring a prior `set_view_mode` switch.
    pub(crate) fn invoke_loaded_plugin_tool(
        &mut self,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let spec = self
            .plugin_manager
            .all_plugin_tool_specs()
            .into_iter()
            .find(|s| canonical_mcp_plugin_tool_name(s) == tool_name)
            .ok_or_else(|| McpError::UnknownTool(tool_name.to_string()))?;

        let slot_id = parse_optional_slot_id(&args)?;
        let explicit_offset = if crate::plugin_tools::plugin_declares_property(&spec, "offset") {
            None
        } else {
            parse_optional_offset_or_size(&args, "offset")?
        };
        let explicit_len = if crate::plugin_tools::plugin_declares_property(&spec, "length") {
            None
        } else {
            parse_optional_offset_or_size(&args, "length")?
        };
        let raw_tool_args =
            PluginToolArgs::from_json_value(&args).map_err(McpError::InvalidArgs)?;
        let validated_args = crate::plugin_tools::validate_plugin_tool_args(&spec, &raw_tool_args)
            .map_err(McpError::InvalidArgs)?;

        let (bytes_owned, effective_offset) = self.read_bytes_for_plugin_tool(
            slot_id,
            explicit_offset,
            explicit_len,
            spec.slice_policy,
        )?;

        let output = self
            .plugin_manager
            .invoke_plugin_tool_for_view_on_slice(
                &spec.plugin_id,
                &spec.tool_name,
                &bytes_owned,
                effective_offset,
                &validated_args,
            )
            .map_err(McpError::ExecutionFailed)?;

        let include_structured = self.supports_structured_content();
        match serde_json::from_str::<serde_json::Value>(&output) {
            Ok(val @ (serde_json::Value::Object(_) | serde_json::Value::Array(_))) => {
                Ok(format_mcp_value_result(val, &mut self.toon_buf, include_structured))
            }
            _ => Ok(format_mcp_tool_result(output, None, false)),
        }
    }

    fn read_file_head_for_plugin_tool(
        &mut self,
        slot_id: Option<crate::slots::SlotId>,
        default_len: usize,
        ceiling: usize,
    ) -> Result<(Vec<u8>, u64), McpError> {
        let slice = self
            .engine
            .read_slot_slice(slot_id, 0, default_len, ceiling)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        Ok((slice.bytes, slice.offset))
    }

    fn read_bounded_plugin_slice(
        &mut self,
        slot_id: Option<crate::slots::SlotId>,
        offset: u64,
        explicit_len: Option<u64>,
        default_len: usize,
        ceiling: usize,
    ) -> Result<(Vec<u8>, u64), McpError> {
        let len = match explicit_len {
            Some(v) => usize::try_from(v).map_err(|_| {
                McpError::InvalidArgs(format!(
                    "Parameter 'length' {} exceeds slice limit {}",
                    v, ceiling
                ))
            })?,
            None => default_len,
        };
        if len > ceiling {
            return Err(McpError::InvalidArgs(format!(
                "Requested length {} exceeds plugin slice limit {}",
                len, ceiling
            )));
        }
        let slice = self
            .engine
            .read_slot_slice(slot_id, offset, len, ceiling)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        Ok((slice.bytes, slice.offset))
    }

    fn read_bytes_for_plugin_tool(
        &mut self,
        slot_id: Option<crate::slots::SlotId>,
        explicit_offset: Option<u64>,
        explicit_len: Option<u64>,
        policy: PluginSlicePolicy,
    ) -> Result<(Vec<u8>, u64), McpError> {
        let (policy_default_len, ceiling) =
            crate::plugin_tools::resolve_plugin_slice_bounds(self.mcp_config.max_read_bytes, policy);
        if policy == PluginSlicePolicy::CursorSlice {
            let offset = match explicit_offset {
                Some(off) => off,
                None => self
                    .engine
                    .resolve_slot_cursor_offset(slot_id)
                    .map_err(|e| McpError::ExecutionFailed(e.to_string()))?,
            };
            return self.read_bounded_plugin_slice(
                slot_id,
                offset,
                explicit_len,
                policy_default_len,
                ceiling,
            );
        }
        if explicit_offset.is_some() || explicit_len.is_some() {
            let offset = explicit_offset.unwrap_or(0);
            let default_len = match policy {
                PluginSlicePolicy::Viewport => self.mcp_config.default_read_bytes.min(ceiling),
                PluginSlicePolicy::FileHead | PluginSlicePolicy::CursorSlice => policy_default_len,
            };
            return self.read_bounded_plugin_slice(slot_id, offset, explicit_len, default_len, ceiling);
        }

        if policy == PluginSlicePolicy::FileHead {
            return self.read_file_head_for_plugin_tool(slot_id, policy_default_len, ceiling);
        }

        let cols = self.mcp_config.default_viewport_cols.max(1);
        let rows = self.mcp_config.default_viewport_rows.max(1);
        self.engine
            .prepare_slot_for_plugin_read(slot_id, cols, rows)
            .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
        if let Some(sid) = slot_id {
            let slot = self
                .engine
                .slots
                .resolve_target(Some(sid))
                .map_err(|e| McpError::ExecutionFailed(e.to_string()))?;
            return Ok((slot.active_viewport_bytes().to_vec(), slot.cursor_offset));
        }
        let bytes = self
            .engine
            .slots
            .focus_slot_ref()
            .map(|s| s.active_viewport_bytes().to_vec())
            .unwrap_or_default();
        Ok((bytes, self.engine.cursor_offset))
    }
}
