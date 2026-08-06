# Phase 2B: Full Host Integration, FFI Soundness, & Plugin System Hardening Specification

This document defines the technical specification, FFI memory safety requirements, TUI graphics fixes, host state decoupling, MCP tool bridges, and panic isolation infrastructure for Phase 2B of `hexing_unit`.

---

## 1. Executive Summary & Goals

Phase 2A established the core C-ABI FFI structures (`src/abi.rs`), dynamic library loader (`src/plugin.rs`), and initial component registry. 

Phase 2B completes the plugin architecture by resolving all identified FFI memory safety hazards, eliminating hidden concrete struct coupling in the host UI, correcting graphics rendering calculations, bridging out-of-band MCP AI tool calls with file buffer data, and implementing automatic panic isolation fallback.

---

## 2. Active Issues to Resolve

### Category 1: C-ABI FFI Soundness (`src/abi.rs`)

1. **FFI Enum Niche Validity Guard** [FINALIZED DECISION]:
   - **Issue**: Reading uninitialized or invalid discriminant bytes into `#[repr(u8)] pub enum FFIPaneWidthKind` or `#[repr(u32)] pub enum FFIStatus` violated Rust enum niche validity.
   - **Finalized Resolution**: Convert both C-ABI enums in `src/abi.rs` (`FFIStatus` and `FFIPaneWidthKind`) to `#[repr(transparent)]` newtype structs wrapping raw primitive integers (`u32` and `u8`) with associated `const` values (`FFIStatus::OK`, `FFIPaneWidthKind::FIXED`, etc.). Zero runtime translation code and 100% immune to enum niche UB.

2. **RAII C-Slice Memory Cleanup Guard (`FFISliceGuard`)** [FINALIZED DECISION]:
   - **Issue**: C-FFI methods (`get_pane_line`, `get_agent_representation`, `invoke_tool`) return C-allocated slices (`FFISlice`). If UTF-8 parsing fails (`as_str()`) or early error paths return before manually calling `vtable.free_slice`, C heap memory leaks on every frame pass.
   - **Finalized Resolution**: Implement `FFISliceGuard<'a>` in `src/abi.rs`:
     ```rust
     pub struct FFISliceGuard<'a> {
         pub slice: FFISlice,
         vtable: &'a FFIPluginVTable,
     }
     impl Drop for FFISliceGuard<'_> {
         fn drop(&mut self) {
             if !self.slice.ptr.is_null() {
                 unsafe { (self.vtable.free_slice)(&mut self.slice) };
             }
         }
     }
     ```
     Wrapping returned C slices in `FFISliceGuard` guarantees `vtable.free_slice` is called on all drop paths (early returns, error handling, or scope exits) with zero memory leaks.

---

### Category 2: TUI Layout, Graphic Rendering & Boundary Math (`src/ui.rs`, `src/picker.rs`, `src/transformer.rs`, `src/plugin.rs`)

1. **Dynamic Viewport Constraint Matching & Zero-Bleed Layout Math** [FINALIZED DECISION]:
   - **Issue**: Static `Proportional(2)` / `Proportional(1)` pane constraints in `ViewportLayout::compute` mismatched the $2.5:1$ width ratio required by `calculate_cols`, starving the Hex pane of columns and causing text spans to write past `inner_rect.width` and bleed across collapsed block borders.
   - **Finalized Resolution**: Eliminate render-time string chopping. `ViewportLayout::compute` measures collapsed border overheads dynamically and sets exact `Constraint::Length(...)` constraints for Address, Hex, and Symbol panes based directly on `transformer.calculate_cols(usable_width)`. Every pane's `inner_rect.width` matches `fill_pane_spans` output to the exact character cell, completely eliminating border bleeding.

2. **CJK & Emoji Display Width & Stateful Multi-Byte Row Boundary Decoding** [FINALIZED DECISION]:
   - **Issue**: `local_x += span.content.chars().count()` in `HexViewComponent` failed to account for 2-cell CJK/emoji characters, causing subsequent continuation marks (`›`) to overwrite characters on screen. Additionally, slicing `decode_utf8_char` to `row_end_byte` prevented multi-byte characters straddling row boundaries from decoding cleanly across rows.
   - **Finalized Resolution**: Restored stateful `continuation_bytes_remaining` counter in `HexSymbolTransformer`. When a multi-byte character straddles a row boundary, its lead character (e.g. `🦀`) decodes on row $N$ and its remaining continuation bytes carry over into row $N+1$ as continuation marks (`›`). In `HexViewComponent` rendering loops, `local_x` is advanced using `unicode_width::UnicodeWidthStr::width(span.content)`, ensuring 2-cell characters advance `local_x` by 2 display cells so continuation marks draw cleanly without overwriting.

3. **Hex View Column Overhead Accounting** [MERGED INTO ITEM 1]:
   - **Status**: Merged into Item 1 (Dynamic Viewport Constraint Matching). Overheads are calculated dynamically in `ViewportLayout::compute` and `calculate_cols`.

4. **Plain Text Minimum Floor Guard & True Logical Line Tracking** [FINALIZED DECISION]:
   - **Issue**: `PlainTextTransformer::calculate_cols` subtracted 35-character hex address widths without a `MIN_BYTES_PER_LINE` floor (returning 0 on narrow screens, causing a total blackout) and incorrectly incremented visual wrapped rows as new line numbers.
   - **Finalized Resolution**: Enforce `MIN_BYTES_PER_LINE = 8` floor in `PlainTextTransformer::calculate_cols` so narrow terminals render at the 8-col minimum and overflow naturally. Shrink the line number pane to a clean 8-col decimal format (`   1`), giving 27 extra columns to text content. Implement true logical line tracking: soft-wrapped continuation rows omit line numbers (showing `↪` or blank) while maintaining exact 1:1 logical line indexing for humans and LLM agent BAML-TOON tables.

5. **Polymorphic Picker Preview Column Delegation** [FINALIZED DECISION]:
   - **Issue**: `PickerComponent` used a hardcoded hex formula assuming 18-character address offsets, bypassing `preview_transformer.calculate_cols` and causing preview pane misalignment or missing preview panes in search overlays.
   - **Finalized Resolution**: Delegate preview column calculation directly to `preview_transformer.calculate_cols(preview_inner.width as usize)`. `PickerComponent` passes the returned `preview_cols` to `preview_transformer.transform(...)` and `fill_pane_spans`, allowing any view (HexSymbol, PlainText, or dynamic plugins) to render preview overlays polymorphically.

6. **Required Crate Dependencies (`Cargo.toml`)** [FINALIZED DECISION]:
   - **Requirements**:
     - `parking_lot = "0.12"`: Provides `ReentrantMutex` for thread-safe, deadlock-free C-FFI pointer management across `Send + Sync` boundaries.
     - `unicode-width = "0.2"`: Provides `UnicodeWidthStr::width(span.content)` to calculate accurate terminal grid cell placement for 2-cell CJK characters and emojis.

---

### Category 3: Host Application State & UI Coupling Decoupling (`src/engine.rs`, `src/ui.rs`, `src/config.rs`)

1. **Generic Cursor Synchronization Method on `ViewComponent`** [FINALIZED DECISION]:
   - **Issue**: `UIApp` used concrete `as_any().downcast_mut::<HexViewComponent>()` to synchronize TUI grid cursors, failing silently for non-hex views (`PlainTextViewComponent`, `PluginTuiView`) and freezing directional navigation highlights.
   - **Finalized Resolution**: Add `fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize)` to the `ViewComponent` trait. `UIApp` calls `sync_local_cursor` polymorphically without downcasting, letting each component convert global offsets into its own local TUI grid coordinates cleanly.

2. **Polymorphic `FileEngine.transformer`, Zero-Copy Self-Buffering & Unified `PluginManager`** [FINALIZED DECISION]:
   - **Issue**: `FileEngine` used static `enum AppTransformer`, preventing dynamic plugin transformer storage. Separately, `ViewMode` was a static enum (`Hex`, `PlainText`), and view switching was fragmented across `UIApp`, `FileEngine`, and `McpServer`.
   - **Finalized Resolution**: 
     - Replace `enum AppTransformer` with `pub transformer: Box<dyn ViewTransformer + Send + Sync>`.
     - `PluginTransformer` implements `ViewTransformer` with 100% architectural symmetry to `HexSymbolTransformer` and `PlainTextTransformer`. It maintains persistent flat `String` buffers (`address_buffer`, `hex_buffer`, `str_esc_buffer`, `agent_buffer`) owned by `self`.
     - During `FileEngine.transform_active_view()`, `PluginTransformer::transform()` clears its persistent buffers (reusing allocated capacity with 0 heap allocations) and fills them via `plugin.call_ffi(...)`. `get_pane_line(&'a self, pane_idx, line_idx)` returns borrowed string slices (`&buf[start..end]`) directly from `self` for lifetime `'a` with 0 `unsafe` and 0 allocations on frame passes.
     - Replace `PluginRegistry` and `ViewRegistry` with a single unified `PluginManager` that owns descriptors and factory closures for all built-in (`"core.hex_symbol"`, `"core.plain_text"`) and dynamic `.dylib` views. `PluginManager::instantiate_view(view_id)` returns a `ViewTriad` tuple (`transformer`, `tui_component`, `mcp_component`). Centralize view switching into `set_active_view(view_id)` which updates `FileEngine` cleanly. Old components drop simultaneously, triggering `NativePlugin::drop()` automatically via RAII when `Arc` count hits 0.

4. **PluginTuiView Action Dispatching & Local Handling** [FINALIZED DECISION]:
   - **Issue**: `PluginTuiView::handle_action` dropped directional navigation actions (`h`/`j`/`k`/`l`, arrows, `PageUp`/`PageDown`), freezing viewport movement when viewing dynamic `.dylib` plugin views.
   - **Finalized Resolution**: Define `PluginTuiView::handle_action` to execute custom local plugin C-FFI actions via `plugin.call_ffi(...)`, map standard navigation keys to host `AppSignal`s (`MoveCursor`, `PageScroll`, `Quit`, `ToggleViewMode`), and return `Ok(false)` for unhandled actions to allow `UIApp` default fallback processing.

5. **Modal TUI View Switcher Overlay (`v` key)** [FINALIZED DECISION]:
   - **Issue**: Pressing `v` in Normal Mode toggled statically between 2 hardcoded modes, making dynamic `.dylib` plugin views undiscoverable.
   - **Finalized Resolution**: Wire pressing `v` in Normal Mode to open a modal view selection picker (`PickerComponent`). The picker queries `PluginManager.available_views()`, displaying all registered built-in and dynamic `.dylib` views with their names and descriptions. Selecting a view calls `set_active_view(selected_id)`, atomically updating `FileEngine`, `UIApp`, and `McpServer`.

---

### Category 4: MCP Protocol, AI Agent TOON Tables & Out-of-Band Tool Execution (`src/mcp.rs`, `src/plugin.rs`)

1. **Scoped Pure-Visualizer Plugin Model & Universal Host MCP Tools** [FINALIZED DECISION]:
   - **Issue**: Attempting to expose arbitrary C-FFI domain tools via JSON schemas in MCP created a structural asymmetry where human TUI users had no Command Palette mechanism to discover or execute those tools.
   - **Finalized Resolution**: Explicitly scope dynamic `.dylib` plugins as pure visualizers across both TUI and MCP interfaces. Universal navigation (`read_viewport`, `set_view_mode`, `navigate_offset`) is handled 100% host-side in `src/mcp.rs`. `PluginMcpView` focuses on formatting viewport data into BAML-TOON tables via `get_agent_representation()`. Custom tool schema parsing is eliminated, keeping the architecture simple, symmetrical, and robust.

2. **FFI Tool Dispatch Passing File Bytes** [SIMPLIFIED / OUT OF SCOPE]:
   - **Status**: Simplified out of scope by adopting the pure-visualizer plugin model. Host navigation and BAML-TOON viewport reads are handled by universal host methods in `src/mcp.rs`.

3. **Isolate Background MCP Stream Requests** [SIMPLIFIED / OUT OF SCOPE]:
   - **Issue**: Previously assumed MCP requests and TUI rendering would run concurrently on the same `FileEngine` instance.
   - **Finalized Resolution**: Hard process isolation. The application operates strictly in either TUI mode or MCP stdio server mode in separate process spaces—never concurrently sharing a `FileEngine` instance within the same process. In MCP mode, `mcp_agent_stream_request` transforming `FileEngine` to `DEFAULT_MCP_COLS` x `DEFAULT_MCP_ROWS` is the primary operation and cannot conflict with TUI rendering.

4. **Expose Discovery & Control Tools in `src/mcp.rs`** [FINALIZED DECISION]:
   - **Issue**: LLM agents using MCP had no standard tool methods to query available views or switch view modes.
   - **Finalized Resolution**: Expose universal host-managed JSON-RPC tools in `src/mcp.rs`: `read_viewport`, `list_available_views`, `set_view_mode`, and `navigate_offset`.

---

### Category 5: Edge Cases, Panic Isolation & Fallback Infrastructure (`src/buffered_file.rs`, `src/engine.rs`, `src/ui.rs`)

1. **Full u64 Address Space Offset Math & Saturating Arithmetic (`src/buffered_file.rs`, `src/engine.rs`)** [FINALIZED DECISION]:
   - **Issue**: Casting `cursor_offset` to `i64` during navigation (`(self.cursor_offset as i64 + byte_delta)`) wraps positive offsets into negative numbers if `cursor_offset` exceeds `i64::MAX` (9.22 Exabytes). `.clamp(0, max_cursor)` then treats the negative value as less than 0 and snaps navigation back to offset 0, limiting file addressability to half the `u64` range.
   - **Finalized Resolution**: Eliminate `as i64` casts on absolute file offsets across both `FileEngine` and `BufferedFileView`. Perform offset arithmetic strictly in `u64` using native `saturating_add` (for forward delta) and `saturating_sub` (for backward delta). This preserves clean separation of concerns (`BufferedFileView` managing the viewport memory window; `FileEngine` managing active cursor offset) while guaranteeing mathematical correctness across the entire 18.44 Exabyte `u64` address space.

2. **Exabyte File Navigation Clamping** [FINALIZED DECISION]:
   - **Status**: Consolidated into Item 1 above. All navigation offset calculations across `BufferedFileView` and `FileEngine` execute strictly in native `u64`.

3. **Panic Isolation Fallback, UI Layer Sync & Sticky Error Banner (`src/plugin.rs`, `src/engine.rs`, `src/ui.rs`)** [FINALIZED DECISION]:
   - **Issue**: If a dynamic C `.dylib` plugin panics or returns a non-zero error status code during `transformer.transform()`, `FileEngine` resetting `self.transformer` to `"core.hex_symbol"` alone left `UIApp.layers[0]` holding the failed `PluginTuiView`, causing host UI layer state desynchronization.
   - **Finalized Resolution**: 
     1. In `NativePlugin::call_ffi`, all C-FFI invocations are wrapped in `std::panic::catch_unwind`.
     2. If `transformer.transform()` panics or returns a non-Ok status code inside `FileEngine`, `FileEngine` sets `EngineStatus::ErrorBanner(...)` and resets `self.transformer` back to `"core.hex_symbol"`.
     3. `UIApp` observes `EngineStatus::ErrorBanner` during `render_view` and automatically calls `replace_base_layer(UIApp::create_layer_view_for_mode(ViewMode::Hex))`, keeping the TUI layer synchronized with the engine fallback.
     4. Red sticky error message (e.g., `"Plugin 'disassembler' failed: execution panic. Reverted to Hex view."`) displays in the footer until dismissed or cleared by navigation.

4. **First-Class Domain Operational Status in `FileEngine` (`src/engine.rs`, `src/ui.rs`, `src/mcp.rs`)** [FINALIZED DECISION]:
   - **Issue**: Operational status (`Ready`, `LoadingBlock`, `SearchPrompt`, `ErrorBanner`) was previously trapped inside TUI rendering logic (`UIApp.footer_state` in `src/ui.rs`), leaving `FileEngine` with only `GrepSearchState`. AI agents using MCP and non-TUI interfaces had no mechanism to observe true engine operational state.
   - **Finalized Resolution**: Elevate operational status into `FileEngine` as an `EngineStatus` enum (`Ready`, `Loading { target_offset: u64 }`, `Searching { query: String }`, `ErrorBanner(String)`). `FileEngine` acts as the single source of truth:
     1. TUI `FooterState` reads `FileEngine::status()` to render the footer status bar.
     2. MCP server (`src/mcp.rs`) reads `FileEngine::status()` to include status headers in BAML-TOON tables (e.g., `# STATUS: Loading (offset 0)`).

5. **Unified 2-Phase `AppSignal` Lifecycle & Elimination of `DeferredTask` (`src/ui.rs`)** [FINALIZED DECISION]:
   - **Issue**: `DeferredTask` was an ad-hoc side-car enum sitting alongside `AppSignal`. Navigation shortcuts like `G` (jump to bottom) and `gg` (jump to top) bypassed `DeferredTask` and executed heavy disk I/O synchronously on the UI thread *before* `terminal.draw()` could run, causing loading feedback to be skipped or immediately erased.
   - **Finalized Resolution**: Completely delete `DeferredTask`. Route all heavy file operations (`JumpToOffset`, `LoadFile`, `StartSearch`) through a clean 2-Phase `AppSignal` Lifecycle:
     - **Phase 1 (Stage & Draw)**: When a signal requires disk I/O, `UIApp` sets `EngineStatus::Loading`, queues the signal in `pending_signal`, and calls `draw()` so the terminal renders frame 0 showing `"Loading..."`.
     - **Phase 2 (Execute)**: On the next tick, `UIApp` executes the pending signal, updates viewport buffers, transitions `EngineStatus` back to `Ready` (or `ErrorBanner`), and draws the resulting view.

---

## 3. Execution Roadmap

| Step | Task Description | Target Files |
| :---: | :--- | :--- |
| **1** | Refactor dynamic plugin engine to `NativePlugin` architecture (`EP_NATIVE_PLUGIN_ARCHITECTURE.md`) | `src/abi.rs`, `src/plugin.rs` |
| **2** | TUI Rendering & Cell Width Calculations (span clipping at `max_x`, `unicode_width`, column formulas) | `src/ui.rs`, `src/picker.rs`, `src/transformer.rs`, `src/plugin.rs` |
| **3** | Host State Decoupling (`EngineStatus` domain state in `FileEngine`, `ViewComponent::sync_local_cursor`, polymorphic `FileEngine.transformer`) | `src/engine.rs`, `src/ui.rs`, `src/mcp.rs`, `src/buffered_file.rs` |
| **4** | Dynamic `ViewMode` & `ViewRegistry` Host Integration (modal View Switcher picker for `v` key) | `src/config.rs`, `src/ui.rs`, `src/plugin.rs` |
| **5** | MCP Tool Execution & Out-of-Band File Slice Integration | `src/mcp.rs`, `src/plugin.rs` |
| **6** | Fallback & Signal Infrastructure (Eliminate `DeferredTask`, 2-phase `AppSignal` lifecycle, `FooterState::ErrorBanner`, panic fallback, `u64` saturating offsets) | `src/engine.rs`, `src/ui.rs`, `src/buffered_file.rs` |
| **7** | Full Integration & Verification Test Suite | `tests/` |

---

## 4. Verification Plan

- `cargo check`
- `cargo test` across all 114+ unit tests and integration suites
- `cargo clippy --all-targets -- -D warnings`

---

## 5. Issues Resolved & Superseded by `NativePlugin` Architecture (`EP_NATIVE_PLUGIN_ARCHITECTURE.md`)

The following FFI memory safety and thread concurrency issues from the original hardening review are **fully resolved or superseded** by adopting the Unified `NativePlugin` Root Handle specified in `EP_NATIVE_PLUGIN_ARCHITECTURE.md`:

1. **Mutex Lock Scope Across FFI Calls**:
   - *Original Issue*: `DynamicPluginTransformer` dropped `MutexGuard` before calling `vtable` functions, creating C pointer data races across threads.
   - *Resolved By*: `NativePlugin::call_ffi` holds `MutexGuard` continuously across foreign C function pointer execution. Triad components contain zero lock code.

2. **Unsound Lifetime Extension (`transmute`) & Use-After-Free**:
   - *Original Issue*: `get_pane_line` and `get_agent_representation` used `std::mem::transmute` to extend string buffer lifetimes, creating dangling pointers when buffers reallocated.
   - *Resolved By*: Deleted string cache vector and transmute calls. Triad components own returned `String` instances or fill caller buffers directly via `call_ffi`.

3. **Unbounded `Box::leak` Memory Allocations**:
   - *Original Issue*: `transformer.id()`, `view_id()`, and `ffi_pane_to_pane_metadata()` called `Box::leak` on every frame render, permanently leaking memory.
   - *Resolved By*: `NativePlugin` holds `PluginDescriptor` with interned strings (`Arc<str>` / `'static str`). No per-frame heap leaks occur.

4. **Early-Return Memory Leak Guard for `out_slice`**:
   - *Original Issue*: Early returns via `?` in `get_pane_line` and `invoke_tool` skipped `vtable.free_slice`.
   - *Resolved By*: RAII scope guards inside `NativePlugin::call_ffi` handle `free_slice` cleanup automatically on all return paths.

5. **Dynamic Library Handle Preservation**:
   - *Original Issue*: `scan_plugin_dir` dropped `_lib` handles (`dlclose`), unloading dynamic plugin code segments while pointers were active.
   - *Resolved By*: `NativePlugin` owns `_library: Arc<libloading::Library>`. As long as any Triad component (`PluginTransformer`, `PluginTuiView`, `PluginMcpView`) exists, the library handle stays in memory.

6. **Safe `clone_box()` Failure Recovery**:
   - *Original Issue*: `DynamicPluginTransformer::clone_box()` panicked if plugin cloning failed.
   - *Resolved By*: `PluginTransformer` holds `Arc<NativePlugin>`. Cloning a `PluginTransformer` is a safe, cheap atomic pointer increment (`Arc::clone`) with zero risk of panic.
