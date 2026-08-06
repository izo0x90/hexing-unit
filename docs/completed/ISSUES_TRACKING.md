# ISSUES_TRACKING.md — Pluggable Viewer Architecture & Engine Logic Audit

This tracking file catalogs the logical edge cases, regressions, and concurrency hazards identified during the independent logical audit of the physical Rust implementation. All issues listed below have been systematically resolved and verified.

---

## Resolved Issues Status

### 1. [CRITICAL] Divide-by-Zero Protection on Extremely Narrow Widths / Split Screens — **RESOLVED**
* **Location**: `src/ui.rs` (`MainView::calculate_layouts`)
* **Resolution**: `bytes_per_line` is explicitly clamped to a minimum value of 8 (`layout_consts::MIN_BYTES_PER_LINE`), guaranteeing `cols > 0` under any terminal window dimension or split screen layout.

---

### 2. [HIGH] `load_prev` Backward Scrolling Chunk-Sliding Underflow — **RESOLVED**
* **Location**: `src/buffered_file.rs` (`BufferedFile::load_offset_absolute`)
* **Resolution**: Replaced underflowing arithmetic with `saturating_sub` absolute offset calculation and `slide_view(by_bytes)` boundary sliding.

---

### 3. [HIGH] Concurrency Violation Panic during Background Grep Search — **RESOLVED**
* **Location**: `src/ui.rs` (`UIApp::handle_signal` and `signal_will_reload`)
* **Resolution**: Completely deleted the `ensure_cursor_visible` backdoor and unconsumed action fallback in `dispatch_action`. All relative slides (`RequestSlide`) and absolute offset jumps (`JumpToOffset`) are funneled through `signal_will_reload` to intercept background search locks before executing `handle_signal` single-point mutation.

---

### 4. [LOW] C1 Unicode Control & Zero-Width Character Leakage — **RESOLVED**
* **Location**: `src/buffered_file.rs` (`get_special_char_replacement` & `is_bidi_or_zero_width`)
* **Resolution**: Extended `get_special_char_replacement` to check `ch.is_control() || is_bidi_or_zero_width(ch)`, properly replacing C1 control characters (`U+0080..=U+009F`), Bidi directional overrides (`U+202A..=U+202E`), and zero-width format characters (`U+200B`, `U+FEFF`) with `special_chars::OTHER` (`·`).
