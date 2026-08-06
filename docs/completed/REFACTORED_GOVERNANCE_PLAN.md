# Refactored Codebase Governance & Pure Test Enforcement Plan

## Executive Summary
This document establishes the authoritative technical blueprint to remediate previous governance shortcuts, purge all custom bypass attributes (`#[allow(ast_governance)]`), centralize all magic literals (numeric and string) into `src/config.rs`, eliminate all production `.unwrap()` / `.expect()` calls, and calibrate `tests/ast_governance.rs` for pure, un-bypassed enforcement natively inside `cargo test`.

---

## Non-Negotiable Architectural Mandates

1. **Zero Bypass Attributes**: No `#[allow(ast_governance)]` or `#![allow(ast_governance)]` attributes anywhere in `src/`. No meta-linters or anti-bypass linter abstractions.
2. **Absolute Zero Unwraps in Production**: No `.unwrap()` or `.expect()` calls in non-test production code (`src/` outside `#[cfg(test)]`) for ANY reason, including in-memory string formatting (`write!`).
3. **Absolute Literal Centralization**:
   - **No magic numeric literals $> 1$`** in production code outside `src/config.rs` (except explicit bitwise masks `0xFF`, `0xFFFF`).
   - **No magic string literals** in production code outside `src/config.rs` or `src/logo_data.rs`.
   - All operational parameters, buffer capacities, column defaults, pane identifiers, header strings, search patterns, and layout constants must be declared as `Config` fields, `pub const` constants, or `enum` variants inside `src/config.rs`.

---

## Detailed Remediation Workflow

### Phase 1: Complete Bypass Purge (`src/`)
Remove all 30 occurrences of `#[allow(ast_governance)]` and `#![allow(ast_governance)]` across:
- `src/engine.rs`
- `src/mcp.rs`
- `src/search.rs`
- `src/transformer.rs`
- `src/main.rs`
- `src/welcome.rs`
- `src/buffered_file.rs`
- `src/picker.rs`
- `src/config.rs`
- `src/ui.rs`

---

### Phase 2: Literal Centralization into `src/config.rs`
Replace all raw literals across `src/` with centralized constants, `Config` options, or `enum`s:

1. **Pane Identifiers & Header Strings (`src/ui.rs`, `src/transformer.rs`)**:
   - Replace string matching (`"address"`, `"hex"`, `"symbol"`, `"line_num"`, `"content"`) with `PANE_ID_ADDRESS`, `PANE_ID_HEX`, `PANE_ID_SYMBOL`, `PANE_ID_LINE_NUM`, `PANE_ID_CONTENT` or `PaneKind` enum variants from `src/config.rs`.
2. **Buffer Capacities & Page Sizes (`src/buffered_file.rs`, `src/engine.rs`)**:
   - Declare `BUFFER_PAGE_SIZE`, `DEFAULT_VIEW_CAPACITY`, `MAX_SEARCH_BUFFER_SIZE` as constants in `src/config.rs` and reference them by name.
3. **Column Arithmetic & Formatting Constants (`src/transformer.rs`)**:
   - Replace raw numbers (`16`, `8`, `3`, `4`) with `BYTES_PER_ROW`, `HEX_RADIX`, `ADDRESS_WIDTH_CHAR` from `src/config.rs`.
4. **UI Titles & Logo Assets (`src/welcome.rs`, `src/picker.rs`)**:
   - Ensure all static UI string assets reside in `src/config.rs` or `src/logo_data.rs`.

---

### Phase 3: Absolute Error Handling (Zero Production Unwraps)
Refactor production logic in `src/` to eliminate all panic sites:

1. **In-Memory Formatting (`src/transformer.rs`)**:
   - Replace `write!(self.buffer, ...).unwrap()` with `let _ = write!(self.buffer, ...);`.
2. **Thread Lock Guards (`src/buffered_file.rs`)**:
   - Replace `Arc::get_mut(...).expect(...)` with explicit `Result` error returns (`Err(Error::ConcurrencyLockError)`).
3. **Stream & Line Accessors (`src/mcp.rs`, `src/engine.rs`)**:
   - Replace `.unwrap()` calls on line slices and stream requests with `?` or `if let Ok(...)` matching.

---

### Phase 4: Calibrate `tests/ast_governance.rs` for Absolute Precision
Update the AST visitor in `tests/ast_governance.rs`:

1. **Rule 1 (Zero Unwraps)**: Disallow `.unwrap()` and `.expect()` in non-test, non-const production logic. (Remove false-positive checks on safe `.unwrap_or(...)` / `.unwrap_or_default()` fallback methods).
2. **Rule 2 (Magic Values - Numbers & Strings)**:
   - Fail any numeric literal $> 1$ (except bit masks `0xFF`/`0xFFFF`) and string literals in non-test production code outside `src/config.rs` and `src/logo_data.rs`.
3. **Rule 3 (Cognitive Complexity)**: Track true *nested* block depth (incrementing depth only when `if`/`loop`/`match` blocks are nested inside each other) rather than linearly summing flat sequential branches.
4. **Rule 4 (Import Boundaries)**: Enforce layer isolation (`src/transformer.rs` and `src/config.rs` must not import `ratatui::widgets`).
5. **Rule 6 (System Calls)**: Enforce that `src/transformer.rs` does not call `Instant::now()` or `std::fs` directly.
6. **Rule 7 (Code Metrics)**: Evaluate eSLOC and statement limits fairly on clean AST statements without false positives.

---

### Phase 5: Full Verification Matrix
Execute all programmatic validation tests to confirm un-bypassed compliance:

```bash
# 1. Run all unit and integration tests
cargo test

# 2. Run AST governance explicitly
cargo test --test ast_governance

# 3. Run Zero-Allocation Dynamic Profiler
RUST_TEST_THREADS=1 cargo test --test zero_allocation_steady_state -- --nocapture

# 4. Run Property Fuzzing Suite
cargo test --test fuzz_transformers

# 5. Check Linter & Compiler Standards
cargo clippy --all-targets -- -D warnings
```

---

## Verification Checklist
- [ ] All 30 `ast_governance` allow attributes removed from `src/`.
- [ ] No anti-bypass meta-linters created.
- [ ] All magic numbers ($> 1$) and magic strings in production code centralized into `src/config.rs` / `src/logo_data.rs`.
- [ ] All production `.unwrap()` / `.expect()` calls in `src/` eliminated.
- [ ] `tests/ast_governance.rs` passes clean with zero false positives and zero bypass tags.
- [ ] All 5 programmatic test suites pass natively via `cargo test`.
- [ ] `cargo clippy --all-targets -- -D warnings` passes clean.
