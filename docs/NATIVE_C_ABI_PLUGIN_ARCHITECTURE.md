# Native C-ABI Shared Library Plugin Architecture (`.dylib` / `.so`)

This document defines the architectural specification, FFI signatures, memory safety invariants, thread-safety bounds, panic boundaries, and refactoring plan to support external binary plugins compiled to native dynamic shared libraries (`.dylib` on macOS, `.so` on Linux) loaded via `dlopen`/`libloading`.

---

## 1. Core Abstractions & FFI Signatures

### A. FFI Return Status Enum (`src/abi.rs`)
To ensure panic safety across FFI boundaries and prevent `std::process::abort()` when a plugin encounters an error, all FFI methods return explicit status codes:

```rust
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FFIStatus {
    Ok = 0,
    Panic = 1,
    Error = 2,
    InvalidArg = 3,
}
```

### B. C-ABI Boundary Types & Memory Ownership Invariants (`src/abi.rs`)
```rust
#[repr(C)]
pub struct FFISlice {
    pub ptr: *const u8,
    pub len: usize,
}

impl FFISlice {
    /// Safe null-checked slice conversion preventing Undefined Behavior
    pub unsafe fn as_byte_slice<'a>(&self) -> Option<&'a [u8]> {
        if self.ptr.is_null() {
            if self.len == 0 { Some(&[]) } else { None }
        } else {
            Some(std::slice::from_raw_parts(self.ptr, self.len))
        }
    }

    /// Safe UTF-8 conversion helper for C string slices
    pub unsafe fn as_str<'a>(&self) -> Result<&'a str, std::str::Utf8Error> {
        let bytes = self.as_byte_slice().unwrap_or(&[]);
        std::str::from_utf8(bytes)
    }
}
```

#### Memory Invariant for `FFISlice` Out-Pointers:
> **Strict Memory Invariant**: Memory pointers returned in `FFISlice` by `get_pane_line` and `get_agent_representation` **MUST point to pre-allocated, plugin-owned persistent buffers** valid until the next `transform` pass. The host **NEVER frees, reallocates, or takes heap ownership** of `FFISlice` pointers.

```rust
#[repr(C)]
pub struct FFIPaneMetadata {
    pub id: FFISlice,                  // e.g. "address", "disasm"
    pub header: FFISlice,              // Matches PaneMetadata.header
    pub kind: u8,                      // 0 = Header, 1 = Content
    pub fixed_width: usize,            // 0 if proportional
    pub proportional_weight: u16,      // 0 if fixed
    pub worst_case_factor: usize,      // Multiplier for TOON pre-allocation
}

#[repr(C)]
pub struct FFIPluginManifest {
    pub plugin_id: FFISlice,           // e.g. "org.hexing.x86_disasm"
    pub plugin_name: FFISlice,         // e.g. "x86_64 Disassembler"
    pub panes_ptr: *const FFIPaneMetadata,
    pub panes_len: usize,
    pub mcp_tool_json_schema: FFISlice, // JSON Schema for LLM agents
}
```

### C. Single-Symbol VTable Entrypoint Contract (`src/abi.rs`)
To minimize `dlsym` overhead, avoid dynamic symbol fragmentation, prevent ABI layout mismatches, and provide column width negotiation plus cursor context, every plugin exports a **single initialization symbol** returning a static C VTable:

```rust
pub const HEXING_ABI_VERSION: u32 = 1;

#[repr(C)]
pub struct FFIPluginVTable {
    pub abi_version: u32,
    pub manifest: extern "C" fn() -> FFIPluginManifest,
    pub create: extern "C" fn() -> *mut c_void,
    pub calculate_cols: extern "C" fn(inst: *const c_void, total_width: usize) -> usize,
    pub transform: extern "C" fn(
        inst: *mut c_void,
        bytes_ptr: *const u8,
        len: usize,
        cols: usize,
        start_offset: u64,
        cursor_offset: u64,
    ) -> FFIStatus,
    pub line_count: extern "C" fn(inst: *const c_void, out_count: *mut usize) -> FFIStatus,
    pub get_pane_line: extern "C" fn(
        inst: *const c_void,
        pane_idx: usize,
        line_idx: usize,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub get_agent_representation: extern "C" fn(
        inst: *const c_void,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub invoke_tool: extern "C" fn(
        inst: *mut c_void,
        tool_name: FFISlice,
        args_json: FFISlice,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub destroy: extern "C" fn(inst: *mut c_void),
}

// Single required C export per .dylib / .so plugin:
extern "C" {
    fn hexing_plugin_init() -> FFIPluginVTable;
}
```

### D. Host Plugin Wrapper & Thread Synchronization (`src/plugin.rs`)
To prevent C data races when concurrent threads (e.g. TUI rendering thread and MCP agent thread) call plugin query methods simultaneously, the host encapsulates `instance: *mut c_void` inside a `std::sync::Mutex`:

```rust
pub struct DynamicPluginTransformer {
    vtable: FFIPluginVTable,
    /// Encapsulate raw C instance pointer inside a Mutex to guarantee
    /// thread safety across concurrent TUI and MCP execution passes.
    /// DECLARATION ORDER IS CRITICAL FOR DROP SAFETY:
    /// `instance` must be dropped BEFORE `lib` so `plugin_destroy(instance)`
    /// is called while the .dylib / .so library remains loaded in process memory.
    instance: std::sync::Mutex<*mut c_void>,
    lib: std::sync::Arc<libloading::Library>,
    panes: Vec<PaneMetadata>,
    id: String,
    agent_schema: String,
}

// Safely implement Send + Sync for FileEngine cross-thread compatibility:
unsafe impl Send for DynamicPluginTransformer {}
unsafe impl Sync for DynamicPluginTransformer {}

impl ViewTransformer for DynamicPluginTransformer {
    fn id(&self) -> &'static str { /* returns cached id slice */ }
    fn panes(&self) -> &[PaneMetadata] { &self.panes }
    fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        let cursor_offset = 0; 
        if let Ok(inst) = self.instance.lock() {
            (self.vtable.transform)(*inst, bytes.as_ptr(), bytes.len(), cols, start_offset, cursor_offset);
        }
    }
    fn line_count(&self) -> usize {
        let mut count = 0;
        if let Ok(inst) = self.instance.lock() {
            if (self.vtable.line_count)(*inst, &mut count) == FFIStatus::Ok {
                return count;
            }
        }
        0
    }
    fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        let mut out = FFISlice { ptr: std::ptr::null(), len: 0 };
        if let Ok(inst) = self.instance.lock() {
            if (self.vtable.get_pane_line)(*inst, pane_idx, line_idx, &mut out) == FFIStatus::Ok {
                return unsafe { out.as_str().ok() };
            }
        }
        None
    }
    fn get_agent_representation<'a>(&'a self) -> &'a str {
        let mut out = FFISlice { ptr: std::ptr::null(), len: 0 };
        if let Ok(inst) = self.instance.lock() {
            if (self.vtable.get_agent_representation)(*inst, &mut out) == FFIStatus::Ok {
                return unsafe { out.as_str().unwrap_or("") };
            }
        }
        ""
    }
}

impl Drop for DynamicPluginTransformer {
    fn drop(&mut self) {
        if let Ok(mut inst) = self.instance.lock() {
            if !inst.is_null() {
                (self.vtable.destroy)(*inst);
                *inst = std::ptr::null_mut();
            }
        }
    }
}
```

### E. Host Plugin Registry Factory (`src/plugin.rs`)
```rust
pub struct PluginLibrary {
    pub lib: std::sync::Arc<libloading::Library>,
    pub vtable: FFIPluginVTable,
    pub manifest: FFIPluginManifest,
    pub plugin_id: String,
}

pub struct PluginRegistry {
    pub libraries: HashMap<String, std::sync::Arc<PluginLibrary>>,
}

impl PluginRegistry {
    pub fn new() -> Self { Self { libraries: HashMap::new() } }
    
    /// Scans a directory for *.dylib (macOS) / *.so (Linux) and loads plugin manifests
    pub fn scan_and_load_dir(&mut self, dir: &std::path::Path) -> crate::Result<usize>;
    
    /// Factory method instantiating a stateful transformer instance for FileEngine
    pub fn create_transformer(&self, plugin_id: &str) -> Option<Box<dyn ViewTransformer>>;
}
```

---

## 2. Refactoring Targets: Factoring Out Native Components

1. **Eliminate `AppTransformer` Enum in Favor of `Box<dyn ViewTransformer>` (`src/buffered_file.rs` & `src/engine.rs`)**:
   - Add `Send + Sync` supertraits to `ViewTransformer`: `pub trait ViewTransformer: Send + Sync`.
   - Replace `pub transformer: AppTransformer` with **`pub transformer: Box<dyn ViewTransformer>`** inside `FileEngine`.
   - Delete `enum AppTransformer` from `src/buffered_file.rs`, eliminating 50+ lines of duplicate manual enum delegation. Both built-in Rust transformers (`HexSymbolTransformer`, `PlainTextTransformer`) and dynamic `.dylib`/`.so` plugins implement `ViewTransformer` directly.

2. **Generic TUI Column Render Loop (`src/ui.rs`)**:
   - Remove hardcoded pane ID string matching (`pane.id == "hex"`, `pane.id == "symbol"`) in `UIApp`.
   - Refactor `UIApp` to render column widths, borders, titles, and text dynamically using `PaneKind` (`Header` vs `Content`) and `PaneMetadata` for any plugin view.

3. **MCP Tool Dispatch (`src/mcp.rs`)**:
   - Update `mcp_agent_stream_request` to support selecting any registered plugin transformer via `engine.set_transformer(Box<dyn ViewTransformer>)`.
   - Leverage `plugin_invoke_tool` to allow AI agents to invoke custom plugin-specific RPC commands safely over JSON-RPC.

---

## 3. Step-by-Step Execution Sequence

1. **Step 1 (FFI C-ABI Module)**: Create `src/abi.rs` defining C-compatible boundary types (`FFISlice`, `FFIPaneMetadata`, `FFIPluginManifest`, `FFIStatus`, `FFIPluginVTable`) with `abi_version`, `cursor_offset`, `calculate_cols`, and `FFISlice` memory ownership invariants.
2. **Step 2 (Plugin Registry & Loader)**: Create `src/plugin.rs` implementing `DynamicPluginTransformer` (with `Mutex<*mut c_void>` for `Send + Sync` and drop-order safety: `instance` dropped before `lib`) and `PluginRegistry` (`Arc<PluginLibrary>`).
3. **Step 3 (Engine `Box<dyn ViewTransformer>` Integration)**: Update `FileEngine` in `src/engine.rs` to hold `Box<dyn ViewTransformer>` and remove the obsolete `AppTransformer` enum from `src/buffered_file.rs`.
4. **Step 4 (Generic TUI Column Rendering)**: Refactor column layout calculation and rendering loops in `src/ui.rs` to rely strictly on `PaneMetadata` and dynamic Ratatui constraint vectors.
5. **Step 5 (MCP Plugin Dispatch & Verification)**: Update `src/mcp.rs` and write comprehensive unit tests verifying C-ABI symbol loading, thread safety, drop safety, and zero-allocation TOON streaming.
