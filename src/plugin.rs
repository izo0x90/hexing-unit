//! Dynamic shared-library loader, C-ABI plugin registry, and `ViewTransformer` factory module.
//!
//! Strictly isolated from frontend presentation modules (`ui`, `mcp`, `ratatui`).

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use parking_lot::Mutex;

use crate::abi::{
    FFIByteSource, FFIMatchRange, FFIPluginVTable,
    FFISlice, FFISliceGuard, FFIStatus, MATCH_RANGE_PADDING_LEN,
};
use crate::backing::BackingReadHandle;
use crate::plugin_source::HostByteSourceCtx;
use crate::config::{
    PaneMetadata, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::engine::FileEngine;
use crate::transformer::{HexSymbolTransformer, PlainTextTransformer, ViewTransformer};

const MAX_PLUGIN_VIEWPORT_LINES: usize = 65_536;

#[derive(Debug, Clone)]
pub struct PluginDescriptor {
    pub id: String,
    pub name: String,
    pub description: String,
    pub file_path: PathBuf,
    pub mcp_tool_json_schema: String,
    pub panes: Vec<PaneMetadata>,
    pub is_builtin: bool,
}

/// Unified C-FFI Root Handle owning descriptor, VTable, lock, and dynamic library handle.
pub struct NativePlugin {
    pub descriptor: PluginDescriptor,
    pub vtable: FFIPluginVTable,
    /// Mutex serializes all FFI calls without aliasing UB across threads or shared instances.
    /// DECLARATION ORDER IS CRITICAL FOR DROP SAFETY:
    /// `instance` MUST be declared BEFORE `_library` so `destroy(instance)` is executed
    /// while the dynamic shared library remains loaded in process memory.
    instance: Mutex<*mut c_void>,
    _library: Option<Arc<libloading::Library>>,
}

unsafe impl Send for NativePlugin {}
unsafe impl Sync for NativePlugin {}

impl NativePlugin {
    pub fn new(
        descriptor: PluginDescriptor,
        vtable: FFIPluginVTable,
        instance: *mut c_void,
        library: Arc<libloading::Library>,
    ) -> Self {
        Self {
            descriptor,
            vtable,
            instance: Mutex::new(instance),
            _library: Some(library),
        }
    }

    /// Constructs a `NativePlugin` backed by an in-process C-ABI vtable without a dynamic library handle.
    pub fn new_in_process(
        descriptor: PluginDescriptor,
        vtable: FFIPluginVTable,
        instance: *mut c_void,
    ) -> Self {
        Self {
            descriptor,
            vtable,
            instance: Mutex::new(instance),
            _library: None,
        }
    }

    /// Centralized executor for all foreign C function calls.
    /// Manages Mutex lock across the entire execution scope, verifies non-null instance pointer,
    /// catches unwinds/panics, and executes inside an isolated unsafe block.
    pub fn call_ffi<F, R>(&self, default: R, f: F) -> R
    where
        F: FnOnce(*mut c_void, &FFIPluginVTable) -> R,
    {
        let guard = self.instance.lock();
        if guard.is_null() {
            return default;
        }
        let res = catch_unwind(AssertUnwindSafe(|| f(*guard, &self.vtable)));
        res.unwrap_or(default)
    }

    /// Invokes a plugin MCP tool across the C-ABI v3 boundary with optional random-access
    /// [`BackingReadHandle`] source.
    pub fn invoke_tool_with_source(
        &self,
        bytes: &[u8],
        offset: u64,
        tool_name: &str,
        args_json: &str,
        source: Option<&BackingReadHandle>,
        explicit_range: bool,
    ) -> crate::Result<String> {
        let tool_slice = FFISlice::from_str_borrowed(tool_name);
        let args_slice = FFISlice::from_str_borrowed(args_json);
        let bytes_ptr = if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        let host_ctx = source.map(|handle| HostByteSourceCtx::for_tool(handle, explicit_range));
        let ffi_source = host_ctx.as_ref().map(HostByteSourceCtx::as_ffi);
        let source_ptr: *const FFIByteSource = ffi_source
            .as_ref()
            .map_or(std::ptr::null(), |src| src as *const FFIByteSource);

        self.call_ffi(
            Err(crate::Error::InvalidOperation("FFI call failed".into())),
            |inst, vtable| {
                let mut out_slice = FFISlice::empty();
                let status = unsafe {
                    (vtable.invoke_tool)(
                        inst,
                        bytes_ptr,
                        bytes.len() as u64,
                        offset,
                        tool_slice,
                        args_slice,
                        &mut out_slice,
                        source_ptr,
                    )
                };
                let guard = FFISliceGuard::new(out_slice, vtable);
                if status == FFIStatus::OK {
                    let res = unsafe { guard.slice.as_str() }
                        .map_err(|e| crate::Error::InvalidOperation(e.to_string()))?
                        .to_string();
                    Ok(res)
                } else {
                    let detail = unsafe { guard.slice.as_str() }
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("Tool invocation failed with status {:?}", status));
                    Err(crate::Error::InvalidOperation(detail))
                }
            },
        )
    }

    /// Invokes a plugin MCP tool across the C-ABI boundary with real viewport bytes and cursor offset.
    pub fn invoke_tool_with_bytes(
        &self,
        bytes: &[u8],
        offset: u64,
        tool_name: &str,
        args_json: &str,
    ) -> crate::Result<String> {
        self.invoke_tool_with_source(bytes, offset, tool_name, args_json, None, false)
    }
}

impl std::fmt::Debug for NativePlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativePlugin")
            .field("descriptor", &self.descriptor)
            .finish()
    }
}

impl Drop for NativePlugin {
    fn drop(&mut self) {
        let mut guard = self.instance.lock();
        let ptr = std::mem::replace(&mut *guard, std::ptr::null_mut());
        if !ptr.is_null() {
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                (self.vtable.destroy)(ptr);
            }));
        }
    }
}

/// Dynamic ViewTransformer implementation with zero-copy persistent flat String buffers.
#[derive(Debug)]
pub struct PluginTransformer {
    pub plugin: Arc<NativePlugin>,
    pub pane_buffers: Vec<String>,
    pub pane_line_span_ranges: Vec<Vec<(usize, usize)>>,
    pub agent_buffer: String,
    ffi_matches_buf: Vec<FFIMatchRange>,
}

impl PluginTransformer {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        let pane_count = plugin.descriptor.panes.len();
        let mut pane_buffers = Vec::with_capacity(pane_count);
        let mut pane_line_span_ranges = Vec::with_capacity(pane_count);
        for _ in 0..pane_count {
            pane_buffers.push(String::new());
            pane_line_span_ranges.push(Vec::new());
        }
        Self {
            plugin,
            pane_buffers,
            pane_line_span_ranges,
            agent_buffer: String::new(),
            ffi_matches_buf: Vec::new(),
        }
    }

    fn prepare_transform_buffers(
        &mut self,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) {
        for buf in &mut self.pane_buffers {
            buf.clear();
        }
        for ranges in &mut self.pane_line_span_ranges {
            ranges.clear();
        }
        self.agent_buffer.clear();
        self.ffi_matches_buf.clear();
        for (idx, m) in matches.iter().enumerate() {
            self.ffi_matches_buf.push(FFIMatchRange {
                start: m.start,
                end: m.end,
                is_active: if active_match_idx == Some(idx) { 1 } else { 0 },
                _padding: [0; MATCH_RANGE_PADDING_LEN],
            });
        }
    }

    fn populate_buffers_locked(&mut self, inst: *mut c_void, vtable: &FFIPluginVTable) {
        let mut count_u64 = 0u64;
        let count_status = unsafe { (vtable.line_count)(inst, &mut count_u64) };
        let line_count = if count_status == FFIStatus::OK {
            usize::try_from(count_u64)
                .unwrap_or(MAX_PLUGIN_VIEWPORT_LINES)
                .min(MAX_PLUGIN_VIEWPORT_LINES)
        } else {
            0
        };
        let pane_count = self.plugin.descriptor.panes.len();
        while self.pane_buffers.len() < pane_count {
            self.pane_buffers.push(String::new());
            self.pane_line_span_ranges.push(Vec::new());
        }
        for pane_idx in 0..pane_count {
            let buf = &mut self.pane_buffers[pane_idx];
            let ranges = &mut self.pane_line_span_ranges[pane_idx];
            for line_idx in 0..line_count {
                let start = buf.len();
                let mut out_slice = FFISlice::empty();
                let status = unsafe {
                    (vtable.get_pane_line)(inst, pane_idx as u64, line_idx as u64, &mut out_slice)
                };
                let guard = FFISliceGuard::new(out_slice, vtable);
                if status == FFIStatus::OK
                    && let Ok(line_str) = unsafe { guard.slice.as_str() }
                {
                    buf.push_str(line_str);
                }
                ranges.push((start, buf.len()));
            }
        }
        let mut agent_slice = FFISlice::empty();
        let agent_status = unsafe { (vtable.get_agent_representation)(inst, &mut agent_slice) };
        let guard = FFISliceGuard::new(agent_slice, vtable);
        if agent_status == FFIStatus::OK
            && let Ok(agent_str) = unsafe { guard.slice.as_str() }
        {
            self.agent_buffer.push_str(agent_str);
        }
    }
}

impl ViewTransformer for PluginTransformer {
    fn clone_box(&self) -> Box<dyn ViewTransformer + 'static> {
        let pane_buffers = self
            .pane_buffers
            .iter()
            .map(|b| String::with_capacity(b.capacity()))
            .collect();
        let pane_line_span_ranges = self
            .pane_line_span_ranges
            .iter()
            .map(|r| Vec::with_capacity(r.capacity()))
            .collect();
        Box::new(Self {
            plugin: Arc::clone(&self.plugin),
            pane_buffers,
            pane_line_span_ranges,
            agent_buffer: String::with_capacity(self.agent_buffer.capacity()),
            ffi_matches_buf: Vec::with_capacity(self.ffi_matches_buf.capacity()),
        })
    }

    fn id(&self) -> &str {
        &self.plugin.descriptor.id
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.plugin.descriptor.panes
    }

    fn pane_widths_for_width(&self, _cols: usize, total_char_width: usize) -> Vec<usize> {
        crate::plugin_tools::compute_plugin_pane_widths(&self.plugin.descriptor.panes, total_char_width)
    }

    fn calculate_cols(&self, total_char_width: usize) -> usize {
        self.plugin.call_ffi(total_char_width, |inst, vtable| {
            let mut out_cols = 0u64;
            let status = unsafe { (vtable.calculate_cols)(inst, total_char_width as u64, &mut out_cols) };
            if status == FFIStatus::OK && out_cols > 0 {
                out_cols as usize
            } else {
                total_char_width
            }
        })
    }

    fn align_to_row_start(&self, offset: u64, cols: usize) -> u64 {
        if cols == 0 {
            return offset;
        }
        let fallback = (offset / cols as u64) * cols as u64;
        self.plugin.call_ffi(fallback, |inst, vtable| {
            let mut out_offset = 0u64;
            let status = unsafe { (vtable.align_to_row_start)(inst, offset, cols as u64, &mut out_offset) };
            if status == FFIStatus::OK {
                out_offset
            } else {
                fallback
            }
        })
    }

    fn offset_to_local_coords(&self, offset: u64, view_start: u64, cols: usize) -> (usize, usize) {
        if cols == 0 || offset < view_start {
            return (0, 0);
        }
        let fallback = {
            let relative = (offset - view_start) as usize;
            (relative / cols, relative % cols)
        };
        self.plugin.call_ffi(fallback, |inst, vtable| {
            let mut row = 0u64;
            let mut col = 0u64;
            let status = unsafe {
                (vtable.offset_to_local_coords)(
                    inst,
                    offset,
                    view_start,
                    cols as u64,
                    &mut row,
                    &mut col,
                )
            };
            if status == FFIStatus::OK {
                (row as usize, col as usize)
            } else {
                fallback
            }
        })
    }

    fn wants_byte_source(&self) -> bool {
        true
    }

    fn transform(
        &mut self,
        bytes: &[u8],
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        self.transform_bounded_with_source(
            bytes,
            cols,
            usize::MAX,
            start_offset,
            cursor_offset,
            matches,
            active_match_idx,
            None,
        )
    }

    fn transform_bounded_with_source(
        &mut self,
        bytes: &[u8],
        cols: usize,
        _max_rows: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
        source: Option<&BackingReadHandle>,
    ) -> crate::Result<()> {
        self.prepare_transform_buffers(matches, active_match_idx);

        let bytes_ptr = if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        };
        let matches_ptr = if self.ffi_matches_buf.is_empty() {
            std::ptr::null()
        } else {
            self.ffi_matches_buf.as_ptr()
        };
        let matches_len = self.ffi_matches_buf.len() as u64;
        let active_idx_i64 = active_match_idx.map(|i| i as i64).unwrap_or(-1);
        let host_ctx = source.map(HostByteSourceCtx::for_viewport);
        let ffi_source = host_ctx.as_ref().map(HostByteSourceCtx::as_ffi);
        let source_ptr: *const FFIByteSource = ffi_source
            .as_ref()
            .map_or(std::ptr::null(), |src| src as *const FFIByteSource);

        let plugin_arc = Arc::clone(&self.plugin);
        let status = plugin_arc.call_ffi(FFIStatus::PANIC, |inst, vtable| {
            let st = unsafe {
                (vtable.transform)(
                    inst,
                    bytes_ptr,
                    bytes.len() as u64,
                    cols as u64,
                    start_offset,
                    cursor_offset,
                    matches_ptr,
                    matches_len,
                    active_idx_i64,
                    source_ptr,
                )
            };
            if st == FFIStatus::OK {
                self.populate_buffers_locked(inst, vtable);
            }
            st
        });

        if status != FFIStatus::OK {
            return Err(crate::Error::InvalidOperation(format!(
                "Plugin transform failed with status {:?}",
                status
            )));
        }
        Ok(())
    }

    fn line_count(&self) -> usize {
        self.pane_line_span_ranges
            .first()
            .map(Vec::len)
            .unwrap_or(0)
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let (buf, ranges) = (
            self.pane_buffers.get(pane_idx)?,
            self.pane_line_span_ranges.get(pane_idx)?,
        );
        if line_idx < ranges.len() {
            let (start, end) = ranges[line_idx];
            if start <= end && end <= buf.len() {
                return Some(&buf[start..end]);
            }
        }
        None
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        &self.agent_buffer
    }

    fn invoke_tool(&self, tool_name: &str, args_json: &str) -> crate::Result<String> {
        self.plugin.invoke_tool_with_bytes(&[], 0, tool_name, args_json)
    }
}

pub use crate::plugin_tools::{
    parse_plugin_tool_specs, validate_mcp_tool_schema, validate_plugin_tool_args,
    PluginLoadWarning, PluginSlicePolicy, PluginToolArgs, PluginToolSpec,
};

pub struct PluginManager {
    pub descriptors: Vec<PluginDescriptor>,
    loaded_plugins: std::collections::HashMap<String, Arc<NativePlugin>>,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginManager {
    /// Creates a `PluginManager` with built-in views only.
    ///
    /// Never reads environment variables (`HOME`, `XDG_*`) or scans filesystem paths;
    /// dynamic plugin discovery is injected top-down via [`PluginManager::from_config`].
    pub fn new() -> Self {
        let mut mgr = Self {
            descriptors: Vec::new(),
            loaded_plugins: std::collections::HashMap::new(),
        };
        mgr.register_builtins();
        mgr
    }

    /// Constructs a `PluginManager` from injected [`crate::app_config::PluginConfig`],
    /// scanning configured `plugin_dirs`, filtering `disabled_plugins`, and returning
    /// structured [`PluginLoadWarning`] diagnostics without panicking.
    pub fn from_config(config: &crate::app_config::PluginConfig) -> (Self, Vec<PluginLoadWarning>) {
        let mut mgr = Self::new();
        let mut warnings = Vec::new();
        for dir in &config.plugin_dirs {
            mgr.scan_plugin_dir_with_warnings(dir, &config.disabled_plugins, &mut warnings);
        }
        (mgr, warnings)
    }

    pub fn register_builtins(&mut self) {
        self.descriptors.push(PluginDescriptor {
            id: TRANSFORMER_ID_HEX_SYMBOL.to_string(),
            name: "Hex Viewer".to_string(),
            description: "Built-in primary hex editor and symbol view".to_string(),
            file_path: PathBuf::new(),
            mcp_tool_json_schema: "{}".to_string(),
            panes: Vec::new(),
            is_builtin: true,
        });
        self.descriptors.push(PluginDescriptor {
            id: TRANSFORMER_ID_PLAIN_TEXT.to_string(),
            name: "Plain Text Viewer".to_string(),
            description: "Built-in plain text line viewer".to_string(),
            file_path: PathBuf::new(),
            mcp_tool_json_schema: "{}".to_string(),
            panes: Vec::new(),
            is_builtin: true,
        });
    }

    /// Registers a loaded or in-process `NativePlugin` into the manager.
    pub fn register_plugin(&mut self, plugin: Arc<NativePlugin>) {
        let desc = plugin.descriptor.clone();
        self.loaded_plugins.insert(desc.id.clone(), plugin);
        self.descriptors.push(desc);
    }

    pub fn scan_plugin_dir(&mut self, dir: &Path) {
        let mut ignored_warnings = Vec::new();
        self.scan_plugin_dir_with_warnings(dir, &[], &mut ignored_warnings);
    }

    fn scan_plugin_dir_with_warnings(
        &mut self,
        dir: &Path,
        disabled_plugins: &[String],
        warnings: &mut Vec<PluginLoadWarning>,
    ) {
        if !dir.exists() {
            return;
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                warnings.push(PluginLoadWarning {
                    path: dir.to_path_buf(),
                    message: format!("failed to read plugin directory: {}", e),
                });
                return;
            }
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();

        for path in paths {
            if !crate::plugin_tools::is_dynamic_library(&path) {
                continue;
            }
            self.try_load_plugin_file(&path, disabled_plugins, warnings);
        }
    }

    fn try_load_plugin_file(
        &mut self,
        path: &Path,
        disabled_plugins: &[String],
        warnings: &mut Vec<PluginLoadWarning>,
    ) {
        let (desc, vtable, lib) = match load_plugin_manifest(path) {
            Ok(loaded) => loaded,
            Err(e) => {
                warnings.push(PluginLoadWarning {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                });
                return;
            }
        };
        if disabled_plugins.iter().any(|d| d == &desc.id || d == &desc.name) {
            return;
        }
        if self.loaded_plugins.contains_key(&desc.id)
            || self.descriptors.iter().any(|d| d.id == desc.id)
        {
            warnings.push(PluginLoadWarning {
                path: path.to_path_buf(),
                message: format!("plugin id '{}' collides with an existing view", desc.id),
            });
            return;
        }
        let mut inst_ptr: *mut c_void = std::ptr::null_mut();
        let status = catch_unwind(AssertUnwindSafe(|| unsafe { (vtable.create)(&mut inst_ptr) }))
            .unwrap_or(FFIStatus::PANIC);
        if status == FFIStatus::OK && !inst_ptr.is_null() {
            self.register_plugin(Arc::new(NativePlugin::new(desc, vtable, inst_ptr, lib)));
        } else {
            warnings.push(PluginLoadWarning {
                path: path.to_path_buf(),
                message: format!("plugin '{}' create() failed with status {:?}", desc.id, status),
            });
        }
    }

    /// Returns all parsed plugin tool specs across every loaded dynamic plugin
    /// (regardless of active view) in deterministic sorted order.
    pub fn all_plugin_tool_specs(&self) -> Vec<PluginToolSpec> {
        let mut specs = Vec::new();
        for desc in &self.descriptors {
            if desc.is_builtin {
                continue;
            }
            specs.extend(parse_plugin_tool_specs(
                &desc.id,
                &desc.id,
                &desc.mcp_tool_json_schema,
            ));
        }
        specs.sort_by(|a, b| {
            a.plugin_id
                .cmp(&b.plugin_id)
                .then_with(|| a.tool_name.cmp(&b.tool_name))
        });
        specs
    }

    /// Invokes any loaded plugin tool by `tool_name` against an explicit byte slice
    /// after validating and sanitizing arguments via [`validate_plugin_tool_args`].
    pub fn invoke_plugin_tool_on_slice(
        &self,
        tool_name: &str,
        bytes: &[u8],
        offset: u64,
        args: &PluginToolArgs,
    ) -> Result<String, String> {
        self.invoke_plugin_tool_on_slice_with_source(tool_name, bytes, offset, args, None, false)
    }

    /// Invokes any loaded plugin tool by `tool_name` with an optional C-ABI v3 [`BackingReadHandle`].
    pub fn invoke_plugin_tool_on_slice_with_source(
        &self,
        tool_name: &str,
        bytes: &[u8],
        offset: u64,
        args: &PluginToolArgs,
        source: Option<&BackingReadHandle>,
        explicit_range: bool,
    ) -> Result<String, String> {
        let spec = self
            .all_plugin_tool_specs()
            .into_iter()
            .find(|s| s.tool_name == tool_name)
            .ok_or_else(|| format!("unknown plugin tool '{}'", tool_name))?;
        self.invoke_plugin_spec_on_slice(&spec, bytes, offset, args, source, explicit_range)
    }

    /// Invokes a specific plugin tool matched by `(plugin_or_view, tool_name)` for CLI dispatch.
    pub fn invoke_plugin_tool_for_view_on_slice(
        &self,
        plugin_or_view: &str,
        tool_name: &str,
        bytes: &[u8],
        offset: u64,
        args: &PluginToolArgs,
    ) -> Result<String, String> {
        self.invoke_plugin_tool_for_view_on_slice_with_source(
            plugin_or_view,
            tool_name,
            bytes,
            offset,
            args,
            None,
            false,
        )
    }

    /// Invokes a specific plugin tool matched by `(plugin_or_view, tool_name)` with an optional
    /// C-ABI v3 [`BackingReadHandle`] random-access byte source.
    #[allow(clippy::too_many_arguments)]
    pub fn invoke_plugin_tool_for_view_on_slice_with_source(
        &self,
        plugin_or_view: &str,
        tool_name: &str,
        bytes: &[u8],
        offset: u64,
        args: &PluginToolArgs,
        source: Option<&BackingReadHandle>,
        explicit_range: bool,
    ) -> Result<String, String> {
        let spec = self
            .all_plugin_tool_specs()
            .into_iter()
            .find(|s| {
                (s.plugin_id == plugin_or_view || s.view_id == plugin_or_view)
                    && s.tool_name == tool_name
            })
            .ok_or_else(|| {
                format!(
                    "plugin '{}' has no tool '{}' (run `hexing-unit plugins` to inspect loaded plugins)",
                    plugin_or_view, tool_name
                )
            })?;
        self.invoke_plugin_spec_on_slice(&spec, bytes, offset, args, source, explicit_range)
    }

    fn invoke_plugin_spec_on_slice(
        &self,
        spec: &PluginToolSpec,
        bytes: &[u8],
        offset: u64,
        args: &PluginToolArgs,
        source: Option<&BackingReadHandle>,
        explicit_range: bool,
    ) -> Result<String, String> {
        let sanitized = validate_plugin_tool_args(spec, args)?;
        let plugin = self
            .loaded_plugins
            .get(&spec.plugin_id)
            .ok_or_else(|| format!("plugin '{}' is not loaded", spec.plugin_id))?;
        let args_json = sanitized.to_json_string()?;
        plugin
            .invoke_tool_with_source(bytes, offset, &spec.tool_name, &args_json, source, explicit_range)
            .map_err(|e| e.to_string())
    }

    pub fn available_views(&self) -> Vec<PluginDescriptor> {
        self.descriptors.clone()
    }

    /// Looks up a loaded native plugin by `view_id` so frontends can construct view-specific adapters.
    pub fn get_native_plugin(&self, view_id: &str) -> Option<Arc<NativePlugin>> {
        self.loaded_plugins.get(view_id).map(Arc::clone)
    }

    /// Uniform factory creating a boxed `ViewTransformer` for built-in and dynamic plugin views.
    pub fn create_transformer(
        &self,
        view_id: &str,
    ) -> crate::Result<Box<dyn ViewTransformer + Send + Sync>> {
        self.create_transformer_with_width_mode(view_id, crate::app_config::HexWidthMode::default())
    }

    /// Uniform factory honoring a configured [`crate::app_config::HexWidthMode`].
    pub fn create_transformer_with_width_mode(
        &self,
        view_id: &str,
        width_mode: crate::app_config::HexWidthMode,
    ) -> crate::Result<Box<dyn ViewTransformer + Send + Sync>> {
        if view_id == TRANSFORMER_ID_HEX_SYMBOL {
            return Ok(Box::new(HexSymbolTransformer::with_width_mode(width_mode)));
        }
        if view_id == TRANSFORMER_ID_PLAIN_TEXT {
            return Ok(Box::new(PlainTextTransformer::new()));
        }
        if let Some(plugin) = self.loaded_plugins.get(view_id) {
            return Ok(Box::new(PluginTransformer::new(Arc::clone(plugin))));
        }
        Err(crate::Error::InvalidOperation(format!(
            "Unknown view ID: {}",
            view_id
        )))
    }

    /// Activates any built-in or dynamic plugin view on `engine` through a single uniform path.
    pub fn set_active_view(&self, view_id: &str, engine: &mut FileEngine) -> crate::Result<()> {
        let transformer =
            self.create_transformer_with_width_mode(view_id, engine.hex_width_mode)?;
        engine.set_transformer(transformer);
        Ok(())
    }
}

pub use crate::plugin_tools::load_plugin_manifest;

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::abi::{FFIPaneMetadata, FFIPaneWidthKind, FFIPluginManifest, HEXING_ABI_VERSION};
    use crate::plugin_tools::ffi_pane_to_pane_metadata;
    use crate::transformer::{PaneKind, PaneWidth};

    fn make_dummy_vtable() -> FFIPluginVTable {
        unsafe extern "C" fn dummy_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_create(_: *mut *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_destroy(_: *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_calculate_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus { unsafe { *out = t; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_align_to_row_start(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus { unsafe { *out = o; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_offset_to_local_coords(_: *const c_void, _: u64, _: u64, _: u64, r: *mut u64, c: *mut u64) -> FFIStatus { unsafe { *r = 0; *c = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_transform(_: *mut c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_line_count(_: *const c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_get_pane_line(_: *const c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_get_agent_representation(_: *const c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_invoke_tool(_: *mut c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_free_slice(_: *mut FFISlice) {}

        FFIPluginVTable {
            abi_version: HEXING_ABI_VERSION,
            _padding0: 0,
            manifest: dummy_manifest,
            create: dummy_create,
            destroy: dummy_destroy,
            calculate_cols: dummy_calculate_cols,
            align_to_row_start: dummy_align_to_row_start,
            offset_to_local_coords: dummy_offset_to_local_coords,
            transform: dummy_transform,
            line_count: dummy_line_count,
            get_pane_line: dummy_get_pane_line,
            get_agent_representation: dummy_get_agent_representation,
            invoke_tool: dummy_invoke_tool,
            free_slice: dummy_free_slice,
        }
    }

    fn make_test_descriptor(id: &str) -> PluginDescriptor {
        PluginDescriptor {
            id: id.to_string(),
            name: "Test Plugin".to_string(),
            description: "A test plugin descriptor".to_string(),
            file_path: PathBuf::from("test.so"),
            mcp_tool_json_schema: "{}".to_string(),
            panes: vec![
                PaneMetadata {
                    id: Cow::Owned("offset".to_string()),
                    header: Cow::Owned("Offset".to_string()),
                    suggested_width: PaneWidth::Fixed(10),
                    kind: PaneKind::Header,
                    worst_case_chars_per_row: |_| 10,
                },
                PaneMetadata {
                    id: Cow::Owned("decoded".to_string()),
                    header: Cow::Owned("Decoded".to_string()),
                    suggested_width: PaneWidth::Proportional(1),
                    kind: PaneKind::Content,
                    worst_case_chars_per_row: |cols| cols * 2,
                },
            ],
            is_builtin: false,
        }
    }

    #[test]
    fn test_native_plugin_mutex_serializes_concurrent_calls() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("mutex.serial.test");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
        let p2 = Arc::clone(&plugin);
        let t = std::thread::spawn(move || p2.call_ffi(0, |_, _| 77));
        let r1 = plugin.call_ffi(0, |_, _| 99);
        assert_eq!(r1, 99);
        assert_eq!(t.join().unwrap(), 77);
    }

    #[test]
    fn test_native_plugin_panic_isolation() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("panic.test");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let plugin = NativePlugin::new_in_process(desc, vtable, inst_ptr);
        let res = plugin.call_ffi(77, |_, _| {
            panic!("C-FFI panic inside callback");
        });
        assert_eq!(res, 77, "Panic should be caught and return fallback default");
    }

    #[test]
    fn test_plugin_transformer_populates_buffers_and_preserves_capacity() {
        static LINE_0_0: &[u8] = b"0x0000";
        static LINE_1_0: &[u8] = b"MOCK_ROW_0";
        static LINE_0_1: &[u8] = b"0x0010";
        static LINE_1_1: &[u8] = b"MOCK_ROW_1";
        static AGENT_REPR: &[u8] = b"# VIEWPORT: mock\nOffset\tDecoded\n0x0000\tMOCK_ROW_0\n0x0010\tMOCK_ROW_1\n";

        unsafe extern "C" fn mock_line_count(_: *const c_void, out: *mut u64) -> FFIStatus {
            unsafe { *out = 2; }
            FFIStatus::OK
        }
        unsafe extern "C" fn mock_get_pane_line(
            _: *const c_void,
            pane_idx: u64,
            line_idx: u64,
            out: *mut FFISlice,
        ) -> FFIStatus {
            let bytes: &[u8] = match (pane_idx, line_idx) {
                (0, 0) => LINE_0_0,
                (1, 0) => LINE_1_0,
                (0, 1) => LINE_0_1,
                (1, 1) => LINE_1_1,
                _ => return FFIStatus::INVALID_ARG,
            };
            unsafe {
                *out = FFISlice {
                    ptr: bytes.as_ptr(),
                    len: bytes.len() as u64,
                };
            }
            FFIStatus::OK
        }
        unsafe extern "C" fn mock_get_agent_repr(_: *const c_void, out: *mut FFISlice) -> FFIStatus {
            unsafe {
                *out = FFISlice {
                    ptr: AGENT_REPR.as_ptr(),
                    len: AGENT_REPR.len() as u64,
                };
            }
            FFIStatus::OK
        }

        let mut vtable = make_dummy_vtable();
        vtable.line_count = mock_line_count;
        vtable.get_pane_line = mock_get_pane_line;
        vtable.get_agent_representation = mock_get_agent_repr;

        let desc = make_test_descriptor("plugin.mock_decoder");
        let mut dummy_inst: u32 = 1;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
        let mut transformer = PluginTransformer::new(plugin);

        assert_eq!(transformer.id(), "plugin.mock_decoder");
        transformer.transform(&[0x01, 0x02], 16, 0, 0, &[], None).unwrap();

        assert_eq!(transformer.line_count(), 2);
        assert_eq!(transformer.get_pane_line(0, 0), Some("0x0000"));
        assert_eq!(transformer.get_pane_line(1, 0), Some("MOCK_ROW_0"));
        assert_eq!(transformer.get_pane_line(0, 1), Some("0x0010"));
        assert_eq!(transformer.get_pane_line(1, 1), Some("MOCK_ROW_1"));
        assert_eq!(transformer.get_pane_line(0, 2), None);
        assert!(transformer.get_agent_representation().contains("MOCK_ROW_1"));

        let cap_pane0 = transformer.pane_buffers[0].capacity();
        let cap_pane1 = transformer.pane_buffers[1].capacity();
        let cap_agent = transformer.agent_buffer.capacity();

        transformer.transform(&[0x03, 0x04], 16, 0, 0, &[], None).unwrap();
        assert_eq!(transformer.pane_buffers[0].capacity(), cap_pane0);
        assert_eq!(transformer.pane_buffers[1].capacity(), cap_pane1);
        assert_eq!(transformer.agent_buffer.capacity(), cap_agent);
    }

    #[test]
    fn test_plugin_transformer_panic_fallback() {
        let mut vtable = make_dummy_vtable();
        unsafe extern "C" fn panicking_transform(
            _: *mut c_void,
            _: *const u8,
            _: u64,
            _: u64,
            _: u64,
            _: u64,
            _: *const FFIMatchRange,
            _: u64,
            _: i64,
            _: *const FFIByteSource,
        ) -> FFIStatus {
            FFIStatus::PANIC
        }
        vtable.transform = panicking_transform;

        let desc = make_test_descriptor("transformer.panic_fallback");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
        let mut transformer = PluginTransformer::new(plugin);

        let res = transformer.transform(&[0x01, 0x02], 16, 0, 0, &[], None);
        assert!(res.is_err(), "Transform should return Error on panic");
    }

    #[test]
    fn test_plugin_manager_create_transformer_and_set_active_view() {
        let mut mgr = PluginManager::new();
        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);

        let hex_tf = mgr.create_transformer(TRANSFORMER_ID_HEX_SYMBOL).unwrap();
        assert_eq!(hex_tf.id(), TRANSFORMER_ID_HEX_SYMBOL);

        mgr.set_active_view(TRANSFORMER_ID_PLAIN_TEXT, &mut engine).unwrap();
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_PLAIN_TEXT);

        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("plugin.custom_disasm");
        let mut dummy_inst: u32 = 7;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
        mgr.register_plugin(plugin);

        assert!(mgr.get_native_plugin("plugin.custom_disasm").is_some());
        mgr.set_active_view("plugin.custom_disasm", &mut engine).unwrap();
        assert_eq!(engine.transformer.id(), "plugin.custom_disasm");

        assert!(mgr.set_active_view("plugin.does_not_exist", &mut engine).is_err());
    }

    #[test]
    fn test_plugin_manager_raii_cleanup_on_drop() {
        static DESTROY_CALLED: AtomicBool = AtomicBool::new(false);
        DESTROY_CALLED.store(false, Ordering::Relaxed);

        unsafe extern "C" fn custom_destroy(_: *mut c_void) -> FFIStatus {
            DESTROY_CALLED.store(true, Ordering::Relaxed);
            FFIStatus::OK
        }

        let mut vtable = make_dummy_vtable();
        vtable.destroy = custom_destroy;

        let desc = make_test_descriptor("manager.raii_cleanup");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;

        {
            let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, inst_ptr));
            let _transformer = PluginTransformer::new(Arc::clone(&plugin));
        }
        assert!(
            DESTROY_CALLED.load(Ordering::Relaxed),
            "NativePlugin::drop should invoke vtable.destroy on Arc drop"
        );
    }

    #[test]
    fn test_ffi_pane_metadata_owned_no_leak() {
        let id = b"disasm";
        let header = b"Disassembly";
        let ffi_pane = FFIPaneMetadata {
            id: FFISlice {
                ptr: id.as_ptr(),
                len: id.len() as u64,
            },
            header: FFISlice {
                ptr: header.as_ptr(),
                len: header.len() as u64,
            },
            width_kind: FFIPaneWidthKind::Proportional,
            kind: 1,
            _padding: [0; 6],
            width_value: 2,
        };

        let meta = unsafe { ffi_pane_to_pane_metadata(&ffi_pane) }.unwrap();
        assert_eq!(meta.id, "disasm");
        assert_eq!(meta.header, "Disassembly");
        assert_eq!(meta.suggested_width, PaneWidth::Proportional(2));
        assert_eq!(meta.kind, PaneKind::Content);
    }

    #[test]
    fn test_validate_mcp_tool_schema() {
        assert!(validate_mcp_tool_schema("").is_ok());
        assert!(validate_mcp_tool_schema("{}").is_ok());
        assert!(validate_mcp_tool_schema(r#"[{"name":"decode","description":"d"}]"#).is_ok());
        assert!(validate_mcp_tool_schema(r#"{"tools":[{"name":"decode"}]}"#).is_ok());
        assert!(validate_mcp_tool_schema("{bad json").is_err());
        assert!(validate_mcp_tool_schema(r#"{"other":1}"#).is_err());
        assert!(validate_mcp_tool_schema(r#"[{"description":"missing name"}]"#).is_err());
    }

    #[test]
    fn test_native_plugin_invoke_tool_with_bytes_passes_viewport_and_offset() {
        unsafe extern "C" fn echo_tool(
            _: *mut c_void,
            bytes_ptr: *const u8,
            bytes_len: u64,
            offset: u64,
            tool_name: FFISlice,
            args_json: FFISlice,
            out_slice: *mut FFISlice,
            _: *const FFIByteSource,
        ) -> FFIStatus {
            let slice = if bytes_ptr.is_null() {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(bytes_ptr, bytes_len as usize) }
            };
            let tool = unsafe { tool_name.as_str() }.unwrap_or("");
            let args = unsafe { args_json.as_str() }.unwrap_or("");
            let msg = format!("{}:{}:{}:{}", tool, offset, slice.len(), args).into_bytes();
            let ptr = msg.as_ptr();
            let len = msg.len() as u64;
            std::mem::forget(msg);
            unsafe { *out_slice = FFISlice { ptr, len }; }
            FFIStatus::OK
        }
        unsafe extern "C" fn free_boxed(s: *mut FFISlice) {
            unsafe {
                if !(*s).ptr.is_null() {
                    let _ = Vec::from_raw_parts((*s).ptr as *mut u8, (*s).len as usize, (*s).len as usize);
                }
            }
        }
        let mut vtable = make_dummy_vtable();
        vtable.invoke_tool = echo_tool;
        vtable.free_slice = free_boxed;
        let desc = make_test_descriptor("plugin.echo");
        let mut inst: u32 = 1;
        let plugin = NativePlugin::new_in_process(desc, vtable, &mut inst as *mut u32 as *mut c_void);
        let out = plugin.invoke_tool_with_bytes(b"ABCD", 42, "inspect", "{}").unwrap();
        assert_eq!(out, "inspect:42:4:{}");
    }
}
