# Implementation Plan: Decoupled TUI Viewport Sliding & Navigation

This document outlines the architectural refactoring plan for a decoupled, event-driven, Qt-style terminal hex/text viewer with cancel-aware searching.

---

## 1. Core Architecture (Decoupled MVC / TUI Coordinator)

```
                     ┌──────────────────────────────────┐
                     │              UIApp               │◄──────┐
                     │          (Orchestrator)          │       │
                     └──────┬─────────────────────┬─────┘       │
                            │                     │             │
    Slide request (by rows) │                     │ Visual Data │ Signals (e.g., MoveOutRowUp)
    & Reload Authorization  │                     │             │
                            ▼                     ▼             │
             ┌──────────────────────┐     ┌───────────────┐     │
             │   BufferedFileView   │     │HexViewComp/etc│─────┘
             │  (2D-Aware Model)    │     │(Pure Visual)  │
             └──────────────────────┘     └───────────────┘
```

---

## 2. Component Boundaries & Responsibilities

### A. `UIApp` (The Master Orchestrator)
* **2D Coordinate Space Owner:** Manages overall layout dimensions (`cols`, `rows`), global searching state, and the viewport.
* **Control Flow Coordinator:** Receives local navigation boundaries or scrolling events (e.g., `PageUp`, `PageDown`, `LineUp`, `LineDown`, or local boundary exits) from child visualizers.
* **Sliding & Authorization:** Triggers viewport sliding on `BufferedFileView` using row-based offsets. Explicitly passes an `allow_reload` authorization flag (denying it if a background search is running).
* **Passive Child Sync:** On viewport sliding or cache reloads, notifies visual subcomponents so they can passively reset or position their local cursors correctly.

### B. `BufferedFileView` (The 2D-Aware Model)
* **Row-to-Byte Translation:** Intrinsically maps 2D viewport coordinates (`cols`, `rows`) to raw byte buffers.
* **Row Slider:** Exposes a high-level `slide_view_by_rows(row_delta: i64, allow_reload: bool) -> Result<bool, Error>` interface.
* **Boundary Checks:** Determines if a slide demands a reload and respects the `allow_reload` directive. Returns `false` or blocks the reload if unauthorized, preventing data modification.

### C. `HexViewComponent` (The Pure Visualizer)
* **No Global Context:** Completely unaware of absolute file offsets, global search spaces, or sliding memory bounds.
* **Local State Representation:** Manages cursor positions solely within its active, local viewport bounds (`0..rows` and `0..cols`).
* **Boundary Signals:** Emits out-of-bounds requests (e.g. `AppSignal::RequestSlideUp(1)` or `AppSignal::RequestPageDown`) when keyboard events attempt to cross the top/bottom boundary of the visual grid.
* **State Synchronization:** Passively accepts state updates or repositioning signals from `UIApp` after a slide has taken place.

---

## 3. Implementation Steps

1. **Model Enhancements (`src/buffered_file.rs`):**
   * Implement `slide_view_by_rows(row_delta: i64, allow_reload: bool) -> Result<bool, Error>`.
   * Add necessary layout and row-boundary checking helper functions.
   * Verify using existing low-level byte sliding checks.

2. **Visual Component Isolation (`src/ui.rs` - `HexViewComponent`):**
   * Change `cursor_offset` to local coordinate tracking (e.g. `local_row: usize`, `local_col: usize` or a simplified localized index).
   * Refactor `handle_action` to return specific signals when attempting to cross local screen boundaries (e.g., cursor up at first row or cursor down at last row).
   * Implement passive repositioning logic based on layout sync notifications from the Orchestrator.

3. **Orchestrator Coordination (`src/ui.rs` - `UIApp`):**
   * Refactor the main event handler to process local-boundary-crossing requests from visualizers.
   * Coordinate the row sliding action with `allow_reload` flags depending on active search states.
   * If authorized, execute the slide, then call sync methods on the active view component to position the cursor appropriately.
   * Handle warning prompts dynamically before allowing reload-triggering slides.

4. **Verification & Refinement:**
   * Run existing and new unit tests to verify cursor-boundary conditions and non-blocking search prompt rollbacks.
   * Perform clippy/formatting checks.
