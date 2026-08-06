# Programmatic Validation & AST Governance Implementation Plan

## Executive Summary
This document specifies the technical blueprint for implementing 5 automated, programmatic test suites and an AST-based governance engine for `hexing_unit`. This suite automates codebase quality, zero-allocation invariants, property-based fuzzing, BAML-TOON reciprocal parity, thread-safety, and agent coding guidelines enforcement natively inside Rust standard test harnesses (`cargo test`).

---

## 1. Dependencies & Infrastructure Setup

To support AST parsing, global memory allocation tracking, property-based fuzzing, and directory crawling in tests, the following `[dev-dependencies]` must be added to `Cargo.toml`:

```toml
[dev-dependencies]
syn = { version = "2.0", features = ["full", "extra-traits", "visit"] }
quote = "1.0"
proc-macro2 = "1.0"
walkdir = "2.5"
proptest = "1.6"
```

---

## 2. Validator 1: AST Codebase Governance Engine (`tests/ast_governance.rs`)

### Objective
Parse all Rust source files (`src/**/*.rs`) using `syn` into abstract syntax trees and enforce non-negotiable architectural invariants and `AGENT_GUIDELINES.md` principles programmatically with zero false positives, zero false negatives, and zero evasive loopholes.

### Compiler-Grade AST Traversal Invariants
1. **Scope Filtering**: The `syn::visit::Visit` walker skips nodes decorated with `#[cfg(test)]`, `#[test]`, or located inside `tests/` directories.
2. **Attribute Escape Hatch**: Supports explicit inline attributes (`#[allow(ast_governance(reason = "..."))]`) parsed via `syn::Attribute`.
3. **Macro AST Expansion & Lexical Safety Net**:
   - For all `syn::ExprMacro` nodes, attempt recursive AST parsing using `syn::parse2::<syn::Expr>` or `syn::parse2::<syn::Block>`.
   - For logging/formatting macros (`format!`, `panic!`, `tracing!`), position 0 is parsed as a format string, while all subsequent arguments are recursively parsed as `syn::Expr` and inspected.
   - If `syn::parse2` fails, apply a fallback token-tree scan over `proc_macro2::TokenStream` searching for forbidden identifiers (`unwrap`, `expect`, `Instant`, `SystemTime`).
4. **Symbol Resolution Table (`PathAliasTable`)**:
   - Walk file-root `syn::ItemUse` declarations before inspecting function bodies. Construct a file-scoped alias table mapping local imports and renames (`use std::time::Instant as StickyTime`) to canonical fully-qualified paths (`std::time::Instant`, `ratatui::style::Color`).
5. **Context-Aware Exemptions**:
   - `const fn`, `const` items, and `const { ... }` blocks are exempt from `.unwrap()` and literal rules when evaluating constant expressions.
   - Trait implementation methods (`impl Trait for Struct`) inherit parameter/return type constraints from trait definitions and are exempt from Rule 5 (weak typing) and Rule 1 (`impl Default`).

### Broadened Agent Guidelines & AST Rules

1. **Dangerous Fallbacks & Silent Failures (Guideline 1)**:
   - **AST Rule (`ExprMethodCall`)**: In non-`const` non-test code, disallow `.unwrap()`, `.expect()`, `.unwrap_or(...)`, `.unwrap_or_default()`, and `.ok()`.
   - **AST Rule (`ExprMatch` & `ExprIf`)**: Flag match arms or `if let Err(...)` statements catching error variants (`Err(_)`, `Err(e)`) whose bodies are empty (`{}`), return silent default values (`Ok(Default::default())`, `Ok(())`), or drop context without explicit logging (`tracing::*`, `log::*`) or error bubbling (`?`).
   - **AST Rule (`Local` & `ExprClosure`)**: Flag `let _ = expr` statements where `expr` returns `Result`, and flag `map_err(|_| CustomError)` closures that drop the underlying error identifier.

2. **Magic Values & Inline Literals (Guideline 2)**:
   - **AST Rule (`ExprLit`)**: Inspect literal expressions in non-`const`/`static` function bodies outside `src/config.rs` and `tests/`. Flag raw numeric constants (excluding `0`, `1`, `2`) and raw string literals used in binary comparisons (`==`, `!=`), method receivers (`.starts_with()`), array slicing, struct field assignments, and function parameters.
   - **Allowed Exemptions**: Format strings in position 0 of formatting macros (`tracing!`, `panic!`, `format!`), explicit bitwise masks (`0xFF`), and TUI display constants in `src/config.rs`.

3. **Deep Nesting & Arrow Code (Guideline 4)**:
   - **AST Rule**: Calculate Cognitive Control Depth per `syn::ItemFn`. Increment depth for `if`, `else if`, `for`, `while`, and `loop`. Treat top-level `match` and `select!` blocks as `+1` total depth. Closures (`ExprClosure`) passed to iterator methods (`.map`, `.and_then`, `.for_each`) accumulate cognitive depth from their enclosing scope. Fail if function cognitive depth > 4.

4. **Leaky Abstractions & Import Boundaries (Guideline 5)**:
   - **AST Rule**: Resolve paths via `PathAliasTable` and enforce layer boundaries:
     - Core domain modules (`src/transformer.rs`, `src/config.rs`, `src/error.rs`) cannot import or reference presentation (`ratatui::*`, `crate::ui::*`) or OS/Storage (`std::fs::*`, `sysinfo`) types across `UseTree`, `ExprPath`, `TypePath`, or `ItemImpl` trait blocks.

5. **Weak / Broad Typing (Guideline 6)**:
   - **AST Rule**: Inspect `FnArg` parameters, `ReturnType`, `FieldsNamed`, `FieldsUnnamed` (tuple structs), and `ItemType` (type aliases) on `pub` declarations across module boundaries (excluding trait implementation methods and boundary modules like `src/mcp.rs`). Disallow generic/unstructured types (`serde_json::Value`, `HashMap<String, String>`, `Box<dyn Any>`, unconstrained `<T: Any>`).

6. **Untestable Clocks & Direct System Calls (Guideline 8)**:
   - **AST Rule**: Inspect `ExprCall`, `ExprPath`, and `ExprMethodCall` inside core domain logic (`src/transformer.rs`). Disallow direct invocations of system clocks (`std::time::Instant::now()`, `std::time::SystemTime::now()`), environment variables (`std::env::*`), process execution (`std::process::*`), filesystem APIs (`std::fs::*`), and non-deterministic random generators (`rand::*`), requiring parameter dependency injection.

7. **Bloated Modules & Item Metrics (Guideline 11)**:
   - **Module Limits**: Categorize limits by module responsibility (UI modules $\le 2500$ eSLOC, domain modules $\le 1000$ eSLOC, max 15 item definitions per module).
   - **Inherent Struct Limits**: Max 12 **inherent methods** (`impl Struct`) per struct, aggregated across all inherent `impl` blocks in the module. Trait implementation methods (`impl Trait for Struct`) are excluded from this limit.
   - **Method Metric Cap**: Maximum 60 **eSLOC** (Effective Source Lines of Code, excluding doc comments, attributes, and blank lines) AND maximum 35 AST statements (`stmts.len()`) per method.

---

## 3. Validator 2: Zero-Allocation Dynamic Steady-State Profiler (`tests/zero_allocation_steady_state.rs`)

### Objective
Ensure that TUI rendering hot-paths (`ViewTransformer::transform()` and `fill_pane_spans()`) perform **exactly 0 heap allocations** during dynamic steady-state execution under active simulated user interaction (frames $2 \dots 10,000$).

### Architecture & Thread Isolation Strategy
1. **Isolated Synchronous Integration Test Binary**: Placed in `tests/zero_allocation_steady_state.rs` and executed strictly synchronously (`RUST_TEST_THREADS=1`) without async runtimes to prevent executor thread-switching or background pool pollution.
2. **RAII Scope Guard & Thread-Local Allocation Gate**: Implement a thread-local allocation tracking guard (`AllocationGuard`) inside a custom `GlobalAlloc`:
   ```rust
   thread_local! {
       static TRACKING_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
   }

   pub struct AllocationGuard;
   impl AllocationGuard {
       pub fn new() -> Self {
           TRACKING_ENABLED.with(|c| c.set(true));
           ALLOC_COUNT.store(0, Ordering::SeqCst);
           AllocationGuard
       }
   }
   impl Drop for AllocationGuard {
       fn drop(&mut self) {
           TRACKING_ENABLED.with(|c| c.set(false));
       }
   }
   ```
   This gates allocation counting strictly to the benchmark thread during steady-state frames, resetting automatically on unwinding/panic and filtering out Rust test runner (`libtest`) background allocations.
3. **Max-Capacity Warmup Phase (Frame 1)**: Invoke `transform()` and `fill_pane_spans()` once using maximum bounded payload size ($N_{\max}$), max columns ($C_{\max}$), and alternating style transitions (digits, null bytes, search match highlights) to force complete initial vector capacity expansion (`segments`, `descriptors`, `raw_spans`).
4. **Pre-allocated Scratch Buffers**: Pre-reserve caller output vector buffers (`scratch: Vec<Span>`) to maximum capacity ($C_{\max} \times 2$) prior to entering the loop.
5. **Dynamic Steady-State Loop (Frames $2 \dots 10,000$)**:
   - Instantiate `AllocationGuard`.
   - Loop 10,000 times while **dynamically mutating state**: toggle search highlights on/off, move active cursor offsets across lines, modify selection bounds, scroll view offsets, and resize TUI pane dimensions.
   - Re-invoke `transform()` and span extraction.
6. **Programmatic Assertion**: Assert `ALLOC_COUNT.load(Ordering::SeqCst) == 0`. Any steady-state heap allocation under dynamic state mutation fails the test.

---

## 4. Validator 3: Allocation-Aware Property-Based Fuzzing Suite (`tests/fuzz_transformers.rs`)

### Objective
Expose `ViewTransformer` implementations (`HexSymbolTransformer`, `PlainTextTransformer`) to millions of generated input vectors and multi-step action sequences to guarantee zero panics, zero index out-of-bounds, zero unexpected heap reallocations, and strict memory safety.

### Expanded Fuzzing Strategies & Sequences (`proptest`)
- **Byte Slices**: Random length byte vectors ($0 \dots 65,536$ bytes) containing arbitrary binary, valid UTF-8, malformed UTF-8, non-ASCII, CJK, and null bytes.
- **Offset Generators**:
  - `start_offset`: `prop_oneof![0..1_000_000, (u64::MAX - 100_000)..u64::MAX]`.
  - `cursor_offset`: `prop_oneof![0..1_000_000, start_offset..=(start_offset + bytes.len() as u64), u64::MAX]`.
- **Boundary Column Widths**: `cols`: `prop_oneof![Just(0), Just(1), 2..1024, Just(usize::MAX)]`.
- **Multi-Byte UTF-8 Splitting**: Explicitly test multi-byte UTF-8 sequences (emojis `🦀`, CJK characters) placed across row column boundaries (`row_start + cols - 1`).
- **Search Matches & Grep Input**: Generate `GrepMatch` vectors with `start > end`, `start == end`, overlapping ranges, and out-of-bounds `active_match_idx` (`Some(usize::MAX)`).
- **Stateful Action-Sequence Fuzzing**: Generate random sequences of 10–50 consecutive state mutations (sequential scrolling, cursor jumps, search match toggling, theme switching) executed on a single transformer instance.

### Dual-Phase Allocation-Aware Property Invariants
1. **Pre-Warm Capacity Phase**: Pre-warm transformer instance to maximum bounded payload limits.
2. **Allocation-Guarded Fuzzing Pass**: Instantiate `AllocationGuard` and execute the fuzzed transformation and span extraction pass.
3. **Invariants Asserted**:
   - `transform()` completes without panic or arithmetic overflow under `u64::MAX` bounds.
   - `ALLOC_COUNT.load(Ordering::SeqCst) == 0` (zero dynamic heap reallocations during steady-state fuzzing).
   - `fill_pane_spans()` produces valid TUI span bounds where total span character length equals `get_pane_line()` length.
   - BAML-TOON Line Count Parity: `get_agent_representation().lines().count() == line_count + 2` (metadata header + table header + content rows).

---

## 5. Validator 4: Reciprocal Parity Validator (`tests/reciprocal_parity.rs`)

### Objective
Guarantee $100\%$ content, coordinate, structural, and layout parity between BAML-TOON tab-delimited agent representations (`get_agent_representation()`) and visual TUI spans (`fill_pane_spans()`).

### Parity Protocol & Header Standard
1. **Payload Matrix**: Generate 100 test payload fixtures representing hex data, source code, ASCII text, empty buffers, and sparse binary files.
2. **Structured BAML-TOON UI Header Standard**: BAML-TOON representations produced by `get_agent_representation()` include explicit structured viewport headers:
   ```text
   # VIEWPORT: start=0x00000000 len=256 cursor=0x00000010 active_match=0x00000008..0x0000000e (1/5)
   address	hex	symbol
   00000000-0000000f	48656c6c6f20576f726c640a	Hello World␤
   ```
3. **Visual Span Extraction**: Call `fill_pane_spans()` for left and right pane descriptors across single-pane and multi-pane (Hex + ASCII side-by-side) layouts.
4. **Loss-Less Parity Assertions**:
   - **Content Parity**: Verify raw text content, control character replacements (e.g. `␀`, `⇥`), line numbers/addresses, and section divider character positions (`│`) match exactly between BAML-TOON text and visual spans.
   - **UI State & Coordinate Parity**: Assert that the `cursor` and `active_match` offsets declared in the BAML-TOON viewport header map to the exact `SpanDescriptor` in `fill_pane_spans()` carrying `Modifier::REVERSED | Modifier::BOLD` or `theme.inc_search`.
   - Assert exact line count, column count, and section divider alignment across both representations.

---

## 6. Validator 5: Concurrency & Object-Safety Harness (`tests/concurrency_thread_safety.rs`)

### Objective
Verify that `ViewTransformer` traits and implementations are fully object-safe, `Send + Sync`, and thread-safe under concurrent execution without shared state corruption, stale data leaks, or thread-local buffer bleeding.

### Architectural Enhancements
1. **Capacity-Preserving Clean-Slate `clone_box()` Contract**: Define `clone_box(&self) -> Box<dyn ViewTransformer + 'static>` on the `ViewTransformer` trait. Implementations pre-reserve identical vector capacities (`String::with_capacity(self.buffer.capacity())`) without copying populated string contents or leaking stale state across thread boundaries.
2. **Shared Lock Contention Benchmark**: Wrap visualizers in `Arc<Mutex<Box<dyn ViewTransformer + 'static>>>` and spawn 16 concurrent threads executing `transform()`, `fill_pane_spans()`, and configuration updates under lock contention.
3. **Lock-Free Thread-Local Worker Pipelines**: Spawn 16 worker threads, each receiving an isolated thread-local instance created via `transformer.clone_box()`, verifying concurrent zero-contention pipeline execution.
4. **Assertions**: Verify zero thread panics, zero poisoned locks, zero buffer bleeding across thread-local instances, and strict compiler object safety under high multi-threaded contention.

---

## 7. Execution & Verification Workflow

```bash
# 1. Run all unit and integration tests including programmatic validators
cargo test

# 2. Run AST governance test explicitly
cargo test --test ast_governance

# 3. Run zero-allocation dynamic steady-state test explicitly
RUST_TEST_THREADS=1 cargo test --test zero_allocation_steady_state -- --nocapture

# 4. Run property fuzzing test explicitly
cargo test --test fuzz_transformers

# 5. Check linting standards
cargo clippy --all-targets -- -D warnings
```

---

## 8. Milestone Matrix

| Milestone | Component | Target File | Status |
| :--- | :--- | :--- | :--- |
| M1 | Cargo Dependencies & Common Fixtures | `Cargo.toml`, `tests/common/mod.rs` | Pending |
| M2 | AST Governance Engine | `tests/ast_governance.rs` | Pending |
| M3 | Zero-Allocation Dynamic Steady-State Profiler | `tests/zero_allocation_steady_state.rs` | Pending |
| M4 | Allocation-Aware Property Fuzzing Suite | `tests/fuzz_transformers.rs` | Pending |
| M5 | Reciprocal Parity Validator | `tests/reciprocal_parity.rs` | Pending |
| M6 | Concurrency & Object-Safety Suite | `tests/concurrency_thread_safety.rs` | Pending |
