# High-Performance File Engine: Architectural Blueprint

This document defines the high-level conceptual model and architectural design principles for the stateful, dual-modality file engine. The engine is headless and supports reciprocal, symmetrical frontends: a Terminal User Interface (TUI) for human interactive viewing and a Model Context Protocol (MCP) server for AI agents.

---

## 1. The Workspace Session Boundary (The Base Node)

*   **Scope:** A `Session` is tied strictly to a single workspace directory (the local directory where the human starts the binary or where the MCP server process is spawned).
*   **Security & Validation:** Any absolute or relative file path requested by the human or agent is validated to ensure it lies within this workspace root boundary.
*   **Ownership:** The session serves as the single stateful context. It manages:
    *   Exactly zero or one active Depth Slot (focused file).
    *   Zero or more active Width Slots (ambient files).
    *   Accumulated persistent search offsets (findings) for files in the workspace.

---

## 2. The Focus Modality: Depth Slot (1 or 0)

*   **Purpose:** Detailed inspection of a single active "Hot File" (supports fast scrolling and SIMD byte-slice matching).
*   **Backing Store:** A flat, contiguous heap RAM buffer (`BufferedFile` / `BufferedFileView`).
*   **Decoupled Lifecycle:** There is exactly **one or zero** files in this slot at any time.
*   **Switching Behavior:** Promoting a new file to the Focus Slot completely closes the previous file, completely releases its heap RAM buffer, and discards its temporary view metadata.

---

## 3. The Ambient Modality: Width Slots (N or 0)

*   **Purpose:** Secondary slot allocations for multi-file workspace inspection, repository searches, and fuzzy previews.
*   **Backing Store:** Operating System memory-mapping (`mmap`) or small localized file chunks.
*   **Resource Footprint:** Virtually zero heap memory. Pages are managed dynamically by the OS kernel's virtual memory subsystem.
*   **Lifecycle:** Width Slots can be dynamically added, updated, read, or removed from the active Session at any time without interfering with the active Focus Slot.

---

## 4. The Performance/Memory Dial (Granular User Tuning)

The engine rejects "black-box" magic, instead offering **absolute explicitness** by putting resource controls directly in the hands of the human or agent:

*   **Granular Tuning Controls:** The user can explicitly configure:
    *   `greedy_buffer_capacity`: The maximum RAM size allocated for the active Depth Slot.
    *   `lazy_chunk_size`: The paging window size for memory-mapped operations.
*   **Performance Trade-off:** 
    *   *Low-Memory Allocation:* Tiny heap footprint. The engine pages frequently from disk, paying a latency penalty but guaranteeing that the application will never crash the host container.
    *   *High-Memory Allocation:* Large flat RAM buffers enabling high-speed RAM-shifting (`copy_within`) and maximum SIMD execution speeds.

---

## 5. Symmetrical Format Engine (Reciprocal Outputs)

To guarantee 100% reciprocity between the human operator and the AI agent, file formatting is stateless and decoupled from presentation:

*   **Stateless Formatter:** A pure utility that takes raw bytes and generates structured address, hex grid, and escaped ASCII string representations.
*   **Symmetrical Dual Dispatch:**
    *   *TUI Controller:* Renders the formatted blocks to the terminal layout.
    *   *MCP Tool Server:* Packages the matching formatted blocks into structured JSON payloads for token-efficient LLM parsing.
