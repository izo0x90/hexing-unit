# Headless File Engine Architecture & Implementation Plan

This document defines the architectural specification, division of responsibilities, static transformer dispatch model, direct proxy interfaces, and step-by-step implementation plan for extracting the headless `FileEngine`.

---

## 1. Core Architectural Objectives

1. **Decouple Data & State Engine from TUI Presentation**: Extract all file buffer management, sliding view coordinate calculations, search thread orchestration, and view transformer calls out of `UIApp` into a headless `FileEngine` struct.
2. **Zero TUI Contagion**: `FileEngine` resides in `src/engine.rs` and contains **zero dependencies** on `ratatui` or `crossterm`.
3. **Static Enum Dispatch for Transformers (`AppTransformer`)**: Replace dynamic boxed trait pointers (`Box<dyn ViewTransformer>`) with a stack-allocated `AppTransformer` enum, guaranteeing **Zero Heap Allocations** during scrolling/view-switching and enabling **100% LLVM compiler inlining**.
4. **Direct Engine Proxying**: `FileEngine` proxies transformer methods (`transform_active_view`, `active_pane_line`, `active_agent_representation`) so that frontends (TUI, MCP Server, CLI) do not reach into internal structures.
5. **Reciprocal Dual Dispatch**:
   - **TUI (`UIApp`)**: Queries `FileEngine::active_pane_line(pane, line)` to render Ratatui widgets.
   - **MCP (`McpServer`)**: Queries `FileEngine::active_agent_representation()` to emit compact, zero-allocation BAML-TOON string streams over JSON-RPC.
   - **CLI (`CliDumper`)**: Drives `FileEngine` headlessly for streaming stdout dumper outputs.

---

## 2. High-Level Abstraction Diagram

```
                          ┌────────────────────────────────────────┐
                          │               FileEngine               │
                          │        (Pure Data, I/O & Search)       │
                          │                                        │
                          │  - Workspace Boundary                  │
                          │  - Focus Slot (BufferedFileView)       │
                          │  - Ambient Slots (Width Slots / mmap)  │
                          │  - AppTransformer (Hex / PlainText)    │
                          │  - Grep Search Subsystem               │
                          └───────────────────┬────────────────────┘
                                              │
         ┌────────────────────────────────────┼────────────────────────────────────┐
         │                                    │                                    │
         ▼                                    ▼                                    ▼
┌──────────────────┐               ┌──────────────────┐               ┌──────────────────┐
│   TUI App & UI   │               │    MCP Server    │               │    CLI Dumper    │
│   Components     │               │   (Agent App)    │               │    (CLI App)     │
│                  │               │                  │               │                  │
│ - KeyBindings &  │               │ - JSON-RPC stdio │               │ - stdout dumper  │
│   Vim sequences  │               │ - Tool RPC calls │               │ - Streaming view │
│ - Grid Cursor    │               │   (read_view,    │               │   formatting     │
│   (row, col)     │               │    search_file)  │               │                  │
│ - UI Components  │               │ - Direct TOON    │               │ - Zero UI /      │
│   (HexViewComp,  │               │   payload stream │               │   Zero TUI       │
│    PickerComp)   │               │                  │               │                  │
│ - Ratatui Render │               │ - Zero UI /      │               │                  │
│   & Layout Rects │               │   Zero TUI       │               │                  │
└──────────────────┘               └──────────────────┘               └──────────────────┘
```

---

## 3. Structural Signatures & Types

### A. `ViewMode` Enum & Helper (`src/config.rs`)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Hex,
    PlainText,
}

impl ViewMode {
    /// Pure state transition function returning the next view mode in sequence
    pub fn next(self) -> ViewMode {
        match self {
            ViewMode::Hex => ViewMode::PlainText,
            ViewMode::PlainText => ViewMode::Hex,
        }
    }
}
```

### B. `AppTransformer` Static Dispatch Enum (`src/buffered_file.rs`)
```rust
pub enum AppTransformer {
    HexSymbol(HexSymbolTransformer),
    PlainText(PlainTextTransformer),
}

impl AppTransformer {
    pub fn id(&self) -> &'static str {
        match self {
            AppTransformer::HexSymbol(t) => t.id(),
            AppTransformer::PlainText(t) => t.id(),
        }
    }

    pub fn panes(&self) -> &[PaneMetadata] {
        match self {
            AppTransformer::HexSymbol(t) => t.panes(),
            AppTransformer::PlainText(t) => t.panes(),
        }
    }

    pub fn transform(&mut self, bytes: &[u8], cols: usize, start_offset: u64) {
        match self {
            AppTransformer::HexSymbol(t) => t.transform(bytes, cols, start_offset),
            AppTransformer::PlainText(t) => t.transform(bytes, cols, start_offset),
        }
    }

    pub fn line_count(&self) -> usize {
        match self {
            AppTransformer::HexSymbol(t) => t.line_count(),
            AppTransformer::PlainText(t) => t.line_count(),
        }
    }

    pub fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str> {
        match self {
            AppTransformer::HexSymbol(t) => t.get_pane_line(pane_idx, line_idx),
            AppTransformer::PlainText(t) => t.get_pane_line(pane_idx, line_idx),
        }
    }

    pub fn get_agent_representation<'a>(&'a self) -> &'a str {
        match self {
            AppTransformer::HexSymbol(t) => t.get_agent_representation(),
            AppTransformer::PlainText(t) => t.get_agent_representation(),
        }
    }
}
```

### C. Headless `FileEngine` Struct (`src/engine.rs`)
```rust
pub struct FileEngine {
    pub workspace_root: std::path::PathBuf,
    pub file_view: Option<BufferedFileView>,
    pub file_path: Option<std::path::PathBuf>,
    pub retained_capacity: usize,

    pub view_mode: ViewMode,
    pub transformer: AppTransformer,
    pub cursor_offset: u64,
    pub is_dirty: bool,

    // Search Subsystem
    pub grep_state: crate::search::GrepSearchState,
    pub grep_receiver: Option<std::sync::mpsc::Receiver<crate::Result<crate::search::GrepSearchResult>>>,
    pub grep_thread: Option<std::thread::JoinHandle<()>>,

    // Scanners
    pub shared_picker: fff_search::SharedFilePicker,
    pub shared_frecency: fff_search::SharedFrecency,
}
```

---

## 4. `FileEngine` Direct Proxy Interface Methods

```rust
impl FileEngine {
    /// Pure state setter for ViewMode
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        if self.view_mode == mode { return; }
        self.view_mode = mode;
        self.transformer = match mode {
            ViewMode::Hex => AppTransformer::HexSymbol(HexSymbolTransformer::new()),
            ViewMode::PlainText => AppTransformer::PlainText(PlainTextTransformer::new()),
        };
        self.is_dirty = true;
    }

    /// Single-pass byte formatting for active viewport
    pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
        if let Some(ref mut fv) = self.file_view {
            fv.resize(cols, rows);
            let start_offset = (fv.buffer_offset() + fv.start as u64) as usize;
            if self.is_dirty || self.transformer.line_count() == 0 {
                let bytes = fv.active_bytes();
                self.transformer.transform(bytes, cols, start_offset);
                self.is_dirty = false;
            }
        }
    }

    /// TUI row slice lookup proxy
    pub fn active_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.transformer.get_pane_line(pane_idx, line_idx)
    }

    /// MCP TOON stream lookup proxy
    pub fn active_agent_representation(&self) -> &str {
        self.transformer.get_agent_representation()
    }
}
```

---

## 5. Step-by-Step Execution Plan

### Phase 1: `ViewMode` and `AppTransformer` Setup
- Update `src/config.rs` with `ViewMode::next()`.
- Define `AppTransformer` static dispatch enum in `src/buffered_file.rs`.

### Phase 2: Create `FileEngine` (`src/engine.rs`)
- Create `src/engine.rs` with `FileEngine` struct and proxy methods.
- Expose `pub mod engine;` in `src/lib.rs`.

### Phase 3: Refactor `UIApp` (`src/ui.rs`)
- Embed `pub engine: FileEngine` in `UIApp`.
- Delegate file loading, viewport sliding, view mode toggling, and search commands to `self.engine`.
- Retain TUI-only presentation state in `UIApp` (theme, keybindings, ratatui rect layout cache).

### Phase 4: Streamline `src/mcp.rs` and `src/main.rs`
- Update `mcp_agent_stream_request` to take `&mut FileEngine` headlessly without ratatui or `UIApp` mocks.
- Update `src/main.rs` to initialize `FileEngine` first and pass it into `UIApp`.

### Phase 5: Verification & Unit Tests
- Execute `cargo check` and `cargo test` to verify all 80 workspace unit tests pass with zero regressions.
