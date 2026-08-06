# Engineering Proposal (EP): Native Plugin Architecture Refactoring

## 1. Executive Summary

This Engineering Proposal (EP) details the architectural refactoring of the C-ABI dynamic `.dylib` plugin system in `hexing_unit`. 

It replaces the previous fragmented plugin implementation (`DynamicPluginTransformer`, separate `vtable` parameters, scattered `Mutex` locks, and scattered `unsafe` blocks) with a **Unified `NativePlugin` Root Handle** and a **Unified View Triad** wrapper pattern.

---

## 2. Core Architectural Principles

1. **Encapsulated FFI Boundary**: All C-ABI interaction, `Mutex` thread synchronization, null-pointer checks, panic boundaries (`catch_unwind`), and `unsafe` function pointer calls are strictly isolated inside a single struct method: `NativePlugin::call_ffi`.
2. **Zero `unsafe` Leaks**: All host-facing components (`PluginTransformer`, `PluginTuiView`, `PluginMcpView`) are 100% safe Rust code with zero `unsafe` blocks and zero lock management.
3. **Shared Ownership (`Arc<NativePlugin>`)**: The dynamic `.dylib` handle, instance pointer, C vtable, and metadata are owned by `NativePlugin`. The three Triad wrapper components hold `Arc<NativePlugin>` reference-counted handles.
4. **Automated RAII Cleanup**: When the last `Arc<NativePlugin>` handle drops, `NativePlugin` automatically executes `(vtable.destroy)(instance)` and unloads the dynamic library safely.

---

## 3. Structural Specification

```
                               ┌──────────────────────────────────────────────┐
                               │              NativePlugin                    │
                               │ -------------------------------------------- │
                               │ - descriptor: PluginDescriptor               │
                               │ - vtable: FFIPluginVTable                    │
                               │ - instance: Mutex<*mut c_void>               │
                               │ - _library: Arc<libloading::Library>         │
                               │ -------------------------------------------- │
                               │ + call_ffi(...) [Single safe FFI entry point]│
                               └──────────────────────┬───────────────────────┘
                                                      │
                       ┌──────────────────────────────┼──────────────────────────────┐
                       │                              │                              │
                       ▼                              ▼                              ▼
          ┌──────────────────────────┐   ┌──────────────────────────┐   ┌──────────────────────────┐
          │    PluginTransformer     │   │      PluginTuiView       │   │      PluginMcpView       │
          │  (impl ViewTransformer)  │   │   (impl ViewComponent)   │   │  (impl McpViewComponent) │
          └──────────────────────────┘   └──────────────────────────┘   └──────────────────────────┘
```

---

## 4. Component Definitions

### 4.1 Root Handle: `NativePlugin`

```rust
pub struct NativePlugin {
    pub descriptor: PluginDescriptor,
    vtable: FFIPluginVTable,
    // ReentrantMutex allows nested calls on the same thread without deadlocking
    instance: parking_lot::ReentrantMutex<*mut c_void>,
    _library: Arc<libloading::Library>,
}

impl NativePlugin {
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
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            f(*guard, &self.vtable)
        }));
        res.unwrap_or(default)
    }
}

impl Drop for NativePlugin {
    fn drop(&mut self) {
        let guard = self.instance.lock();
        if !guard.is_null() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                (self.vtable.destroy)(*guard);
            }));
        }
    }
}
```

### 4.2 Unified View Triad Wrappers

#### A. `PluginTransformer` (Data & Layout)
```rust
pub struct PluginTransformer {
    pub plugin: Arc<NativePlugin>,
    // Persistent flat buffers owned by self, populated during transform()
    pub address_buffer: String,
    pub hex_buffer: String,
    pub str_esc_buffer: String,
    pub agent_buffer: String,
    pub address_line_span_ranges: Vec<(usize, usize)>,
    pub hex_line_span_ranges: Vec<(usize, usize)>,
    pub str_line_span_ranges: Vec<(usize, usize)>,
}

impl ViewTransformer for PluginTransformer {
    fn id(&self) -> &str { ... }
    fn panes(&self) -> &[PaneMetadata] { ... }
    
    fn calculate_cols(&self, total_char_width: usize) -> usize {
        self.plugin.call_ffi(total_char_width, |inst, vtable| {
            let mut out_cols = 0u64;
            let status = (vtable.calculate_cols)(inst, total_char_width as u64, &mut out_cols);
            if status == FFIStatus::OK && out_cols > 0 {
                out_cols as usize
            } else {
                total_char_width
            }
        })
    }

    fn transform(&mut self, file_bytes: &[u8], offset: u64, cols: usize, rows: usize) -> crate::Result<()> {
        // Clear persistent buffers (reusing allocated capacity with 0 heap allocations)
        self.address_buffer.clear();
        self.hex_buffer.clear();
        self.str_esc_buffer.clear();
        self.agent_buffer.clear();

        // Populate buffers via plugin.call_ffi(...)
        ...
        Ok(())
    }

    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        // Returns borrowed string slices directly from self.address_buffer/hex_buffer/str_esc_buffer
        // 100% safe Rust, 0 unsafe, 0 transmute, 0 allocations on frame passes
        ...
    }
}
```

#### B. `PluginTuiView` (Interactive TUI Component)
```rust
pub struct PluginTuiView {
    pub plugin: Arc<NativePlugin>,
    pub key_bindings: ViewKeyBindings,
}

impl ViewComponent for PluginTuiView {
    // ... render_data_area, handle_action, key_bindings delegated via plugin.call_ffi
}
```

#### C. `PluginMcpView` (AI Tool Execution)
```rust
pub struct PluginMcpView {
    pub plugin: Arc<NativePlugin>,
}

impl McpViewComponent for PluginMcpView {
    fn tool_schemas(&self) -> Vec<serde_json::Value> { ... }
    fn invoke_tool(&mut self, tool_name: &str, args: serde_json::Value) -> Result<serde_json::Value, McpError> {
        // ... delegated via plugin.call_ffi
    }
}
```

---

## 5. Benefits & Outcomes

1. **Safety**: Guarantees no data races across thread calls by keeping `MutexGuard` locked for the full duration of FFI function pointer execution.
2. **Maintainability**: Replaces repetitive locking and `unsafe` blocks in 10+ methods with a single call to `plugin.call_ffi(...)`.
3. **Sound Memory Management**: Leverages `Arc<NativePlugin>` RAII for automatic library and C-instance lifecycle management.
4. **Complete Host Decoupling**: The host interacts strictly through clean, safe Rust traits (`ViewTransformer`, `ViewComponent`, `McpViewComponent`).
