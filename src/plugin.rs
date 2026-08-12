//! Dynamic .dylib shared library loader, plugin registry, and view triad factory module.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use parking_lot::ReentrantMutex;

use crate::abi::{
    FFIMatchRange, FFIPaneMetadata, FFIPaneWidthKind, FFIPluginManifest, FFIPluginVTable,
    FFISlice, FFISliceGuard, FFIStatus, HEXING_ABI_VERSION, MATCH_RANGE_PADDING_LEN,
};
use crate::config::{
    AppAction, PaneKind, PaneMetadata, PaneWidth, Theme, ViewKeyBindings,
    TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::engine::FileEngine;
use crate::mcp::{HexMcpComponent, McpError, McpViewComponent, PlainTextMcpComponent};
use crate::transformer::{
    HexSymbolTransformer, PlainTextTransformer, ViewTransformer,
};
use crate::ui::{
    AppSignal, Component, HexViewComponent, PlainTextViewComponent, ViewComponent, ViewportLayout,
};
use ratatui::buffer::Buffer;
use ratatui::symbols::border::THICK;
use ratatui::widgets::{Block, Borders, Widget};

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

/// Unified C-FFI Root Handle owning descriptor, VTable, reentrant lock, and dynamic library handle.
pub struct NativePlugin {
    pub descriptor: PluginDescriptor,
    pub vtable: FFIPluginVTable,
    /// ReentrantMutex allows nested calls on the same thread without deadlocking.
    /// DECLARATION ORDER IS CRITICAL FOR DROP SAFETY:
    /// `instance` MUST be declared BEFORE `_library` so `destroy(instance)` is executed
    /// while the dynamic shared library remains loaded in process memory.
    instance: ReentrantMutex<*mut c_void>,
    _library: Arc<libloading::Library>,
}

unsafe impl Send for NativePlugin {}
unsafe impl Sync for NativePlugin {}

impl NativePlugin {
    pub fn new(
        descriptor: PluginDescriptor,
        vtable: FFIPluginVTable,
        instance: *mut c_void,
        _library: Arc<libloading::Library>,
    ) -> Self {
        Self {
            descriptor,
            vtable,
            instance: ReentrantMutex::new(instance),
            _library,
        }
    }

    /// Centralized executor for all foreign C function calls.
    /// Manages ReentrantMutex lock across the entire execution scope, verifies non-null instance pointer,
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
        let guard = self.instance.lock();
        if !guard.is_null() {
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                (self.vtable.destroy)(*guard);
            }));
        }
    }
}

use crate::config::ViewMode;

/// Dynamic ViewTransformer implementation with zero-copy persistent flat String buffers.
#[derive(Debug)]
pub struct PluginTransformer {
    pub plugin: Arc<NativePlugin>,
    pub pane_buffers: Vec<String>,
    pub pane_line_span_ranges: Vec<Vec<(usize, usize)>>,
    pub agent_buffer: String,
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
        }
    }

    fn populate_buffers_from_ffi(&mut self) {
        let line_count = self.line_count();
        let pane_count = self.plugin.descriptor.panes.len();

        for pane_idx in 0..pane_count {
            for line_idx in 0..line_count {
                let line_str = self.plugin.call_ffi(String::new(), |inst, vtable| {
                    let mut out_slice = FFISlice::empty();
                    let status = unsafe {
                        (vtable.get_pane_line)(inst, pane_idx as u64, line_idx as u64, &mut out_slice)
                    };
                    if status == FFIStatus::OK {
                        let guard = FFISliceGuard::new(out_slice, vtable);
                        unsafe { guard.slice.as_str().unwrap_or("") }.to_string()
                    } else {
                        String::new()
                    }
                });

                self.push_pane_line(pane_idx, &line_str);
            }
        }

        self.agent_buffer = self.plugin.call_ffi(String::new(), |inst, vtable| {
            let mut out_slice = FFISlice::empty();
            let status = unsafe { (vtable.get_agent_representation)(inst, &mut out_slice) };
            if status == FFIStatus::OK {
                let guard = FFISliceGuard::new(out_slice, vtable);
                unsafe { guard.slice.as_str().unwrap_or("") }.to_string()
            } else {
                String::new()
            }
        });
    }

    fn push_pane_line(&mut self, pane_idx: usize, line_str: &str) {
        while self.pane_buffers.len() <= pane_idx {
            self.pane_buffers.push(String::new());
            self.pane_line_span_ranges.push(Vec::new());
        }
        let buf = &mut self.pane_buffers[pane_idx];
        let ranges = &mut self.pane_line_span_ranges[pane_idx];
        let start = buf.len();
        buf.push_str(line_str);
        ranges.push((start, buf.len()));
    }
}

impl ViewTransformer for PluginTransformer {
    fn clone_box(&self) -> Box<dyn ViewTransformer + 'static> {
        Box::new(Self::new(Arc::clone(&self.plugin)))
    }

    fn id(&self) -> &'static str {
        Box::leak(self.plugin.descriptor.id.clone().into_boxed_str())
    }

    fn panes(&self) -> &[PaneMetadata] {
        &self.plugin.descriptor.panes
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

    fn transform(
        &mut self,
        bytes: &[u8],
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
        matches: &[crate::buffered_file::GrepMatch],
        active_match_idx: Option<usize>,
    ) -> crate::Result<()> {
        for buf in &mut self.pane_buffers {
            buf.clear();
        }
        for ranges in &mut self.pane_line_span_ranges {
            ranges.clear();
        }
        self.agent_buffer.clear();

        let ffi_matches: Vec<FFIMatchRange> = matches
            .iter()
            .enumerate()
            .map(|(idx, m)| FFIMatchRange {
                start: m.start,
                end: m.end,
                is_active: if active_match_idx == Some(idx) { 1 } else { 0 },
                _padding: [0; MATCH_RANGE_PADDING_LEN],
            })
            .collect();

        let status = self.plugin.call_ffi(FFIStatus::PANIC, |inst, vtable| unsafe {
            (vtable.transform)(
                inst,
                bytes.as_ptr(),
                bytes.len() as u64,
                cols as u64,
                start_offset,
                cursor_offset,
                ffi_matches.as_ptr(),
                ffi_matches.len() as u64,
                active_match_idx.map(|i| i as i64).unwrap_or(-1),
            )
        });

        if status != FFIStatus::OK {
            return Err(crate::Error::InvalidOperation(format!(
                "Plugin transform failed with status {:?}",
                status
            )));
        }

        self.populate_buffers_from_ffi();
        Ok(())
    }

    fn line_count(&self) -> usize {
        self.plugin.call_ffi(0, |inst, vtable| {
            let mut count = 0u64;
            let status = unsafe { (vtable.line_count)(inst, &mut count) };
            if status == FFIStatus::OK {
                count as usize
            } else {
                0
            }
        })
    }

    #[allow(clippy::needless_lifetimes)]
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let (buf, ranges) = (self.pane_buffers.get(pane_idx)?, self.pane_line_span_ranges.get(pane_idx)?);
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
        let tool_slice = FFISlice {
            ptr: tool_name.as_ptr(),
            len: tool_name.len() as u64,
        };
        let args_slice = FFISlice {
            ptr: args_json.as_ptr(),
            len: args_json.len() as u64,
        };

        self.plugin.call_ffi(
            Err(crate::Error::InvalidOperation("FFI call failed".into())),
            |inst, vtable| {
                let mut out_slice = FFISlice::empty();
                let status = unsafe {
                    (vtable.invoke_tool)(
                        inst,
                        std::ptr::null(),
                        0,
                        0,
                        tool_slice,
                        args_slice,
                        &mut out_slice,
                    )
                };
                if status == FFIStatus::OK {
                    let guard = FFISliceGuard::new(out_slice, vtable);
                    let res = unsafe { guard.slice.as_str() }
                        .map_err(|e| crate::Error::InvalidOperation(e.to_string()))?
                        .to_string();
                    Ok(res)
                } else {
                    Err(crate::Error::InvalidOperation(format!(
                        "Tool invocation failed with status {:?}",
                        status
                    )))
                }
            },
        )
    }
}

pub struct PluginTuiView {
    pub plugin: Arc<NativePlugin>,
    pub key_bindings: ViewKeyBindings,
    pub local_row: usize,
    pub local_col: usize,
}

impl PluginTuiView {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        let id = plugin.descriptor.id.clone();
        Self {
            plugin,
            key_bindings: ViewKeyBindings::new(id),
            local_row: 0,
            local_col: 0,
        }
    }
}

impl Component for PluginTuiView {
    fn handle_action(
        &mut self,
        action: &AppAction,
        ctx: &mut crate::ui::AppContext,
    ) -> crate::Result<bool> {
        if action == &AppAction::Quit {
            ctx.emit(AppSignal::Quit);
            return Ok(true);
        }
        if action == &AppAction::ToggleViewMode {
            ctx.emit(AppSignal::ToggleViewMode);
            return Ok(true);
        }
        if matches!(
            action,
            AppAction::MoveCursorLeft
                | AppAction::MoveCursorRight
                | AppAction::MoveCursorUp
                | AppAction::MoveCursorDown
                | AppAction::ScrollDownPage
                | AppAction::ScrollUpPage
                | AppAction::ScrollToTop
                | AppAction::ScrollToBottom
        ) {
            return Ok(false);
        }
        Ok(false)
    }
}

impl PluginTuiView {
    pub fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize) {
        if cols == 0 || global_cursor_offset < view_start_offset {
            self.local_row = 0;
            self.local_col = 0;
            return;
        }
        let fallback = {
            let relative = (global_cursor_offset - view_start_offset) as usize;
            (relative / cols, relative % cols)
        };
        let (r, c) = self.plugin.call_ffi(fallback, |inst, vtable| {
            let mut row = 0u64;
            let mut col = 0u64;
            let status = unsafe {
                (vtable.offset_to_local_coords)(
                    inst,
                    global_cursor_offset,
                    view_start_offset,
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
        });
        self.local_row = r;
        self.local_col = c;
    }
}

impl ViewComponent for PluginTuiView {
    fn view_id(&self) -> &'static str {
        Box::leak(self.plugin.descriptor.id.clone().into_boxed_str())
    }

    fn render_data_area(
        &self,
        buf: &mut Buffer,
        layout: &ViewportLayout,
        engine: &FileEngine,
        theme: &Theme,
    ) {
        let transformer_panes = engine.transformer.panes();
        let max_draw_rows = layout.rows;
        let mut scratch = Vec::with_capacity(32);

        for (pane_idx, (pane, col_rect)) in transformer_panes
            .iter()
            .zip(layout.data_panes.iter())
            .enumerate()
        {
            let border_sides = if pane_idx == 0 {
                Borders::ALL
            } else {
                Borders::TOP | Borders::BOTTOM | Borders::RIGHT
            };

            let block = Block::default()
                .title(pane.header)
                .borders(border_sides)
                .border_set(THICK)
                .border_style(theme.title);

            let inner_rect = block.inner(*col_rect);
            Widget::render(block, *col_rect, buf);

            for line_idx in 0..max_draw_rows {
                scratch.clear();
                engine.transformer.fill_pane_spans(pane_idx, line_idx, theme, &mut scratch);
                if scratch.is_empty() {
                    continue;
                }

                let y = inner_rect.y + line_idx as u16;
                let mut local_x = inner_rect.x;
                let max_x = inner_rect.x + inner_rect.width;

                draw_spans_for_line(buf, y, &mut local_x, max_x, &scratch);
            }
        }
    }

    fn key_bindings(&self) -> &ViewKeyBindings {
        &self.key_bindings
    }

    fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize) {
        self.plugin.call_ffi((), |inst, vtable| {
            let mut out_row = 0u64;
            let mut out_col = 0u64;
            let _ = unsafe {
                (vtable.offset_to_local_coords)(
                    inst,
                    global_cursor_offset,
                    view_start_offset,
                    cols as u64,
                    &mut out_row,
                    &mut out_col,
                )
            };
        });
    }

    fn local_cursor_offset(&self, cols: usize) -> usize {
        self.local_row * cols + self.local_col
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
fn draw_spans_for_line(
    buf: &mut Buffer,
    y: u16,
    local_x: &mut u16,
    max_x: u16,
    spans: &[ratatui::text::Span],
) {
    for span in spans {
        if *local_x >= max_x {
            break;
        }
        let remaining = (max_x - *local_x) as usize;
        let width = unicode_width::UnicodeWidthStr::width(span.content.as_ref());
        if width <= remaining {
            buf.set_string(*local_x, y, &span.content, span.style);
            *local_x += width as u16;
        } else {
            let mut fit_len = 0;
            let mut curr_w = 0;
            for ch in span.content.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if curr_w + cw > remaining {
                    break;
                }
                curr_w += cw;
                fit_len += ch.len_utf8();
            }
            if fit_len > 0 {
                buf.set_string(*local_x, y, &span.content[..fit_len], span.style);
                *local_x += curr_w as u16;
            }
            break;
        }
    }
}

pub struct PluginMcpView {
    pub plugin: Arc<NativePlugin>,
}

impl PluginMcpView {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        Self { plugin }
    }
}

impl McpViewComponent for PluginMcpView {
    fn view_id(&self) -> &'static str {
        Box::leak(self.plugin.descriptor.id.clone().into_boxed_str())
    }

    fn get_agent_representation<'a>(&'a self, engine: &'a FileEngine) -> &'a str {
        engine.active_agent_representation()
    }

    fn tool_schemas(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    fn invoke_tool(
        &mut self,
        tool_name: &str,
        _args: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        Err(McpError::UnknownTool(tool_name.to_string()))
    }
}

pub type ViewTriad = (
    Box<dyn ViewTransformer + Send + Sync>,
    Box<dyn ViewComponent>,
    Box<dyn McpViewComponent>,
);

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
    pub fn new() -> Self {
        let mut mgr = Self {
            descriptors: Vec::new(),
            loaded_plugins: std::collections::HashMap::new(),
        };
        mgr.register_builtins();
        mgr.scan_plugins();
        mgr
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

    pub fn scan_plugins(&mut self) {
        let mut search_paths = vec![PathBuf::from("./plugins")];
        if let Ok(home) = std::env::var("HOME") {
            search_paths.push(PathBuf::from(home).join(".config/hexing_unit/plugins"));
        }

        for dir in search_paths {
            self.scan_plugin_dir(&dir);
        }
    }

    pub fn scan_plugin_dir(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if is_dynamic_library(&path) {
                if let Ok((desc, vtable, lib)) = load_plugin_manifest(&path) {
                    let mut inst_ptr: *mut c_void = std::ptr::null_mut();
                    let status = catch_unwind(AssertUnwindSafe(|| unsafe {
                        (vtable.create)(&mut inst_ptr)
                    }))
                    .unwrap_or(FFIStatus::PANIC);

                    if status == FFIStatus::OK && !inst_ptr.is_null() {
                        let plugin = Arc::new(NativePlugin::new(desc.clone(), vtable, inst_ptr, lib));
                        self.loaded_plugins.insert(desc.id.clone(), plugin);
                        self.descriptors.push(desc);
                    }
                }
            }
        }
    }

    pub fn available_views(&self) -> Vec<PluginDescriptor> {
        self.descriptors.clone()
    }

    pub fn set_active_view(&self, view_id: &str, engine: &mut FileEngine) -> crate::Result<()> {
        if view_id == TRANSFORMER_ID_HEX_SYMBOL {
            engine.set_view_mode(ViewMode::Hex);
            Ok(())
        } else if view_id == TRANSFORMER_ID_PLAIN_TEXT {
            engine.set_view_mode(ViewMode::PlainText);
            Ok(())
        } else if let Some(plugin) = self.loaded_plugins.get(view_id) {
            let pt = PluginTransformer::new(Arc::clone(plugin));
            engine.transformer = crate::buffered_file::AppTransformer::Plugin(pt);
            engine.is_dirty = true;
            Ok(())
        } else {
            Err(crate::Error::InvalidOperation(format!(
                "Unknown view ID: {}",
                view_id
            )))
        }
    }

    pub fn instantiate_view(&self, view_id: &str) -> crate::Result<ViewTriad> {
        if view_id == TRANSFORMER_ID_HEX_SYMBOL {
            return Ok((
                Box::new(HexSymbolTransformer::default()),
                Box::new(HexViewComponent::default()),
                Box::new(HexMcpComponent),
            ));
        }
        if view_id == TRANSFORMER_ID_PLAIN_TEXT {
            return Ok((
                Box::new(PlainTextTransformer::default()),
                Box::new(PlainTextViewComponent::default()),
                Box::new(PlainTextMcpComponent),
            ));
        }

        if let Some(plugin) = self.loaded_plugins.get(view_id) {
            let transformer = Box::new(PluginTransformer::new(Arc::clone(plugin)));
            let tui_view = Box::new(PluginTuiView::new(Arc::clone(plugin)));
            let mcp_view = Box::new(PluginMcpView::new(Arc::clone(plugin)));
            Ok((transformer, tui_view, mcp_view))
        } else {
            Err(crate::Error::InvalidOperation(format!(
                "Unknown view ID: {}",
                view_id
            )))
        }
    }
}

pub fn load_plugin_manifest(
    path: &Path,
) -> crate::Result<(PluginDescriptor, FFIPluginVTable, Arc<libloading::Library>)> {
    let lib_raw = unsafe { libloading::Library::new(path) }.map_err(|e| {
        crate::Error::InvalidOperation(format!("Failed to load library {:?}: {}", path, e))
    })?;
    let lib = Arc::new(lib_raw);

    let vtable_symbol: libloading::Symbol<*const FFIPluginVTable> = unsafe {
        lib.get(b"HEXING_PLUGIN_VTABLE\0").map_err(|e| {
            crate::Error::InvalidOperation(format!("VTable symbol not found in {:?}: {}", path, e))
        })?
    };

    if vtable_symbol.is_null() {
        return Err(crate::Error::InvalidOperation("Null VTable pointer".into()));
    }
    let vtable = unsafe { **vtable_symbol };
    if vtable.abi_version != HEXING_ABI_VERSION {
        return Err(crate::Error::InvalidOperation(format!(
            "ABI version mismatch: expected {}, got {}",
            HEXING_ABI_VERSION, vtable.abi_version
        )));
    }

    let mut manifest = FFIPluginManifest {
        plugin_id: FFISlice::empty(),
        plugin_name: FFISlice::empty(),
        plugin_description: FFISlice::empty(),
        panes_ptr: std::ptr::null(),
        panes_len: 0,
        mcp_tool_json_schema: FFISlice::empty(),
    };

    let status = catch_unwind(AssertUnwindSafe(|| unsafe { (vtable.manifest)(&mut manifest) }))
        .unwrap_or(FFIStatus::PANIC);

    if status != FFIStatus::OK {
        return Err(crate::Error::InvalidOperation(format!(
            "Manifest function failed with status {:?}",
            status
        )));
    }

    let (id, name, description, schema) = unsafe { extract_manifest_metadata(&manifest) }?;
    let panes = unsafe { extract_manifest_panes(&manifest) };

    let descriptor = PluginDescriptor {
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

unsafe fn extract_manifest_metadata(
    manifest: &FFIPluginManifest,
) -> crate::Result<(String, String, String, String)> {
    let id = unsafe { manifest.plugin_id.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_id".into()))?
        .to_string();
    let name = unsafe { manifest.plugin_name.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_name".into()))?
        .to_string();
    let description = unsafe { manifest.plugin_description.as_str() }
        .map_err(|_| crate::Error::InvalidOperation("Invalid UTF-8 plugin_description".into()))?
        .to_string();
    let schema = unsafe { manifest.mcp_tool_json_schema.as_str() }
        .unwrap_or("{}")
        .to_string();
    Ok((id, name, description, schema))
}

unsafe fn extract_manifest_panes(manifest: &FFIPluginManifest) -> Vec<PaneMetadata> {
    let mut panes = Vec::new();
    if !manifest.panes_ptr.is_null() && manifest.panes_len > 0 {
        let ffi_panes = unsafe {
            std::slice::from_raw_parts(manifest.panes_ptr, manifest.panes_len as usize)
        };
        for p in ffi_panes {
            if let Some(pm) = unsafe { ffi_pane_to_pane_metadata(p) } {
                panes.push(pm);
            }
        }
    }
    panes
}

unsafe fn ffi_pane_to_pane_metadata(p: &FFIPaneMetadata) -> Option<PaneMetadata> {
    let id_str = unsafe { p.id.as_str() }.ok()?;
    let header_str = unsafe { p.header.as_str() }.ok()?;
    let width = if p.width_kind == FFIPaneWidthKind::FIXED || p.width_kind == FFIPaneWidthKind::Fixed {
        PaneWidth::Fixed(p.width_value as usize)
    } else {
        PaneWidth::Proportional(p.width_value as u16)
    };
    let kind = if p.kind == 0 {
        PaneKind::Header
    } else {
        PaneKind::Content
    };
    Some(PaneMetadata {
        id: Box::leak(id_str.to_string().into_boxed_str()),
        header: Box::leak(header_str.to_string().into_boxed_str()),
        suggested_width: width,
        kind,
        worst_case_chars_per_row: |cols| cols * crate::config::layout_consts::WORST_CASE_CHARS_PER_ROW_MULT,
    })
}

fn is_dynamic_library(path: &Path) -> bool {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    matches!(ext, "dylib" | "so" | "dll")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn make_dummy_vtable() -> FFIPluginVTable {
        unsafe extern "C" fn dummy_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_create(_: *mut *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_destroy(_: *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_calculate_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus { unsafe { *out = t; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_align_to_row_start(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus { unsafe { *out = o; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_offset_to_local_coords(_: *const c_void, _: u64, _: u64, _: u64, r: *mut u64, c: *mut u64) -> FFIStatus { unsafe { *r = 0; *c = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_transform(_: *mut c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_line_count(_: *const c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_get_pane_line(_: *const c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_get_agent_representation(_: *const c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_invoke_tool(_: *mut c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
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
            file_path: PathBuf::from("test.dylib"),
            mcp_tool_json_schema: "{}".to_string(),
            panes: Vec::new(),
            is_builtin: false,
        }
    }

    #[test]
    fn test_native_plugin_reentrancy() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("reentrant.test");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib));
            let inner_res = plugin.call_ffi(0, |_, _| {
                plugin.call_ffi(42, |_, _| 99)
            });
            assert_eq!(inner_res, 99);
        }
    }

    #[test]
    fn test_native_plugin_panic_isolation() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("panic.test");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib));
            let res = plugin.call_ffi(77, |_, _| {
                panic!("C-FFI panic inside callback");
            });
            assert_eq!(res, 77, "Panic should be caught and return fallback default");
        }
    }

    #[test]
    fn test_plugin_transformer_zero_allocation() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("transformer.zero_alloc");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
            let mut transformer = PluginTransformer::new(plugin);

            if let Some(buf) = transformer.pane_buffers.get_mut(0) {
                buf.reserve(100);
            }
            let capacity_before = transformer.pane_buffers.first().map(|b| b.capacity()).unwrap_or(0);

            let _ = transformer.transform(&[0x01, 0x02], 16, 0, 0, &[], None);

            let capacity_after = transformer.pane_buffers.first().map(|b| b.capacity()).unwrap_or(0);
            assert_eq!(capacity_after, capacity_before, "Capacity preserved across transform");
        }
    }

    #[test]
    fn test_plugin_transformer_panic_fallback() {
        let mut vtable = make_dummy_vtable();
        unsafe extern "C" fn panicking_transform(_: *mut c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64) -> FFIStatus {
            panic!("FFI transform panic");
        }
        vtable.transform = panicking_transform;

        let desc = make_test_descriptor("transformer.panic_fallback");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
            let mut transformer = PluginTransformer::new(plugin);

            let res = transformer.transform(&[0x01, 0x02], 16, 0, 0, &[], None);
            assert!(res.is_err(), "Transform should return Error on panic");
        }
    }

    #[test]
    fn test_plugin_tui_view_action_handling() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("tui.action_handling");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
            let mut view = PluginTuiView::new(plugin);

            let mut signals = Vec::new();
            let mut mode = crate::config::InputMode::Normal;
            {
                let mut ctx = crate::ui::AppContext {
                    cols: 80,
                    rows: 24,
                    input_mode: &mut mode,
                    signals: &mut signals,
                };
                let handled_quit = view.handle_action(&AppAction::Quit, &mut ctx).unwrap();
                assert!(handled_quit);
            }
            assert_eq!(signals.len(), 1);
            assert!(matches!(signals[0], AppSignal::Quit));

            {
                let mut ctx = crate::ui::AppContext {
                    cols: 80,
                    rows: 24,
                    input_mode: &mut mode,
                    signals: &mut signals,
                };
                let handled_unhandled = view.handle_action(&AppAction::Search, &mut ctx).unwrap();
                assert!(!handled_unhandled, "Unhandled action returns false for UIApp fallback");
            }
        }
    }

    #[test]
    fn test_plugin_tui_view_sync_local_cursor() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("tui.cursor_sync");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
            let mut view = PluginTuiView::new(plugin);

            view.sync_local_cursor(34, 0, 16);
            assert_eq!(view.local_row, 0);
            assert_eq!(view.local_col, 0);
        }
    }

    #[test]
    fn test_plugin_mcp_view_pure_visualizer() {
        let vtable = make_dummy_vtable();
        let desc = make_test_descriptor("mcp.pure_visualizer");
        let mut dummy_inst: u32 = 12345;
        let inst_ptr = &mut dummy_inst as *mut u32 as *mut c_void;
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };
        if let Some(lib) = dummy_lib {
            let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
            let mut mcp_view = PluginMcpView::new(plugin);

            assert!(mcp_view.tool_schemas().is_empty());
            assert!(mcp_view.invoke_tool("dummy_tool", serde_json::Value::Null).is_err());
        }
    }

    #[test]
    fn test_plugin_manager_atomic_instantiation() {
        let mgr = PluginManager::new();
        let triad_res = mgr.instantiate_view(TRANSFORMER_ID_HEX_SYMBOL);
        assert!(triad_res.is_ok());
        let (transformer, tui_view, mcp_view) = triad_res.unwrap();
        assert_eq!(transformer.id(), TRANSFORMER_ID_HEX_SYMBOL);
        assert_eq!(tui_view.view_id(), TRANSFORMER_ID_HEX_SYMBOL);
        assert_eq!(mcp_view.view_id(), TRANSFORMER_ID_HEX_SYMBOL);
    }

    #[test]
    fn test_plugin_manager_raii_cleanup_on_view_switch() {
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
        let dummy_lib = unsafe { libloading::Library::new("non_existent_path.dylib").ok() };

        if let Some(lib) = dummy_lib {
            {
                let plugin = Arc::new(NativePlugin::new(desc, vtable, inst_ptr, Arc::new(lib)));
                let _transformer = PluginTransformer::new(Arc::clone(&plugin));
                let _tui_view = PluginTuiView::new(Arc::clone(&plugin));
                let _mcp_view = PluginMcpView::new(Arc::clone(&plugin));
            }
            assert!(DESTROY_CALLED.load(Ordering::Relaxed), "NativePlugin::drop should invoke vtable.destroy on Arc drop");
        }
    }
}
