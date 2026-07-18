# Audit Report: Purging Magic Numbers from Hexing Unit

This document tracks all hardcoded magic numbers inside our codebase, mapping them to explicit constants or configuration-backed variables to guarantee complete interactivity and customizability.

---

## 1. Visual Geometry & Columns / Rows Fallbacks (`src/ui.rs`)

*   [x] **Delete `16` fallback (Lines 476, 746, 972, 1210):**
    *   *Usage:* `unwrap_or(16)` when no terminal layout is cached.
    *   *Fix:* Initialize `UIApp::new` requiring an active terminal geometry `Rect` queried at startup via `ratatui::init()`. This guarantees `cached_layout` is always active, allowing safe access to `layout.bytes_per_line` directly with zero fallbacks.
*   [x] **Delete `10` fallback (Lines 747, 1215):**
    *   *Usage:* `unwrap_or(10)` when no terminal layout is cached.
    *   *Fix:* Safely access `layout.visible_rows` directly with zero fallbacks.
*   [x] **Replace `1` fallback (Line 1785):**
    *   *Usage:* `active_match_index.unwrap_or(1)` for fallback search index display.
    *   *Fix:* Define **`layout_consts::FIRST_MATCH_INDEX = 1`** or derive directly from active match indices.

---

## 2. TUI Layout Math & Panel Splitting (`src/ui.rs`)

*   [x] **Extract Division Factors (Lines 1604, 1606, 1627):**
    *   *Usage:* `/ 3` (splits screen into 3 regions), `* 2` (hex panel ratio), `/ 2` (bytes per text char ratio).
    *   *Fix:* Move to explicit named constants inside `layout_consts`:
        *   `pub const GRID_DIVISION_FACTOR: usize = 3;`
        *   `pub const HEX_COL_WIDTH_FACTOR: usize = 2;`
        *   `pub const BYTES_PER_CHAR_FACTOR: usize = 2;`
*   [x] **Extract Header & Footer Heights (Lines 1643, 1645):**
    *   *Usage:* `Constraint::Length(1)` for vertical terminal slices.
    *   *Fix:* Move to:
        *   `pub const HEADER_HEIGHT_LINES: u16 = 1;`
        *   `pub const FOOTER_HEIGHT_LINES: u16 = 1;`

---

## 3. Hex & String Cell Rendering Logic (`src/ui.rs`)

*   [x] **Extract Iteration Strides & Character Offsets (Lines 1820, 1832, 1833, 1834, 1871, 1873, 1894, 1895, 1896, 1932, 1934):**
    *   *Usage:* `bytes_per_section * 2`, `step_by(2)`, `+ 2`, `.. + 2`, `local_x += 2`.
    *   *Fix:* Standardize layout coordinates using:
        *   `pub const HEX_BYTE_STR_STRIDE: usize = 2;`
*   [x] **Extract Hex Radix (Lines 1835, 1897):**
    *   *Usage:* `u8::from_str_radix(..., 16)`.
    *   *Fix:* Use standard named constant **`crate::config::HEX_RADIX = 16`**.

---

## 4. Interactive Layout Breakpoints (`src/ui.rs`)

*   [x] **Extract Layout Thresholds (Lines 1735, 1746):**
    *   *Usage:* `footer_width >= 95` and `footer_width >= 65` for status-line layouts.
    *   *Fix:* Move to:
        *   `pub const LARGE_LAYOUT_BREAKPOINT: u16 = 95;`
        *   `pub const MEDIUM_LAYOUT_BREAKPOINT: u16 = 65;`

---

## 5. Preview & Search Helper Limits (`src/search.rs` & `src/picker.rs`)

*   [x] **Extract Preview Context Padding (Lines 507, 519 in `src/search.rs`):**
    *   *Usage:* `saturating_sub(60)` and `end_idx + 60` for match preview snippets.
    *   *Fix:* Move to a customizable config field: **`crate::config::SEARCH_PREVIEW_PADDING = 60`**.
*   [x] **Extract Spacings in Fuzzy Finder (Line 407 in `src/picker.rs`):**
    *   *Usage:* `width.saturating_sub(13)` and `/ 4` for computing preview pane column sizes.
    *   *Fix:* Move to:
        *   `pub const ADDRESS_PREFIX_PADDING: u16 = 13;`
        *   `pub const FINDER_PREVIEW_COLUMN_DIVISOR: usize = 4;`
*   [x] **Extract Spacing Multiplier (Line 471 in `src/picker.rs`):**
    *   *Usage:* `cols as u16 * 3`.
    *   *Fix:* Move to:
        *   `pub const FINDER_PREVIEW_SEPARATOR_STRIDE: u16 = 3;`

---

## 6. Timers & Polling Loops (`src/ui.rs`)

*   [x] **Extract Input Timeouts & Tick-Rates (Lines 994, 1026, 1438):**
    *   *Usage:* `Duration::from_millis(500)` (multi-key input timeouts), `Duration::from_millis(30)` (welcome animations), and `Duration::from_millis(1)` (throttle sleeps).
    *   *Fix:* Elevate to config/constants:
        *   `pub const MULTI_KEY_TIMEOUT_MS: u64 = 500;` (inside configuration struct)
        *   `pub const ANIMATION_TICK_RATE_MS: u64 = 30;`
        *   `pub const IDLE_LOOP_SLEEP_MS: u64 = 1;`
