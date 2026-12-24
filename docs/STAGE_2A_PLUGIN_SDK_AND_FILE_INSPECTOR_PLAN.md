# Stage 2A Plan: `crates/hexing-plugin-sdk` + Plugin #1 (`plugin.file_inspector`)

> **Stage Goal:** Establish the canonical, panic-safe Cargo workspace plugin SDK (`HEXING_ABI_VERSION = 2`) as the Single Source of Truth for the host-plugin C-ABI boundary, and ship our first production 3-modality reverse-engineering plugin (`plugin.file_inspector`) verified end-to-end as a compiled `.so` across TUI, CLI, and Pure-TOON MCP.

---

## 1. Architecture & Cargo Workspace Layout

Convert root `Cargo.toml` into a Cargo workspace while preserving root `hexing_unit` as the default member (so existing `cargo test`, `cargo clippy`, `cargo build` commands behave identically):

```text
hexing-unit/
├── Cargo.toml                         # [workspace] members = [".", "crates/hexing-plugin-sdk", "plugins/file_inspector"]
├── src/
│   ├── abi.rs                         # `pub use hexing_plugin_sdk::abi::*;` (Single Source of Truth + layout tests)
│   ├── plugin_tools.rs                # Add declarative `PluginSlicePolicy` (`Viewport` | `FileHead`)
│   └── mcp_tools.rs                   # Honor `spec.slice_policy` when `offset`/`length` omitted
├── crates/
│   └── hexing-plugin-sdk/
│       ├── Cargo.toml                 # Zero-heavy-deps canonical C-ABI + safe Rust trait & export macro
│       └── src/
│           ├── lib.rs                 # Re-exports + `HexingPlugin` trait + `export_plugin!` macro
│           ├── abi.rs                 # Canonical `HEXING_ABI_VERSION`, `FFIStatus`, `FFISlice`, `FFIPluginVTable`, `SyncVTablePtr`
│           ├── ownership.rs           # Safe `Box<[u8]>` FFI slice transfer (`into_owned_ffi_slice` / `free_owned_ffi_slice`)
│           └── text.rs                # Terminal-safe sanitization (control chars, Bidi U+202E, zero-width) + offset parser
└── plugins/
    └── file_inspector/
        ├── Cargo.toml                 # `crate-type = ["cdylib", "rlib"]`; deps: `hexing-plugin-sdk`, `goblin`, `serde`, `serde_json`
        └── src/
            ├── lib.rs                 # `FileInspectorPlugin` impl of `HexingPlugin` + `export_plugin!`
            ├── magic.rs               # Fast signature/MIME detection (ELF, PE, Mach-O, ar, ZIP, PNG, JPEG, PDF, WASM, Gzip, Zstd, XZ, Bzip2, SQLite, Tar, DEX, Java class)
            ├── container.rs           # `goblin` ELF/PE/Mach-O/Archive parser with graceful truncated-slice fallback & bounded output
            ├── va_map.rs              # Bidirectional VA <-> file-offset mapping across sections AND ELF PT_LOAD segments
            ├── entropy.rs             # Sliding-window Shannon entropy + high-entropy anomaly regions + crypto constant scanner
            ├── strings.rs             # Multi-encoding (ASCII, UTF-16LE, UTF-16BE) bounded string extractor with section tagging
            └── view.rs                # 3-pane TUI viewport (`Category | Location | Detail`) + Pure-TOON agent representation
```

### Why This Design Eliminates Structural Drift
- **Single Source of Truth ABI:** `src/abi.rs` re-exports `hexing_plugin_sdk::abi::*`. Any ABI struct field or version change updates host and all plugins atomically at compile time.
- **Exact VTable Export Indirection:** `src/plugin.rs::load_plugin_manifest` loads `HEXING_PLUGIN_VTABLE` as `Symbol<*const FFIPluginVTable>` and dereferences `**vtable_symbol`. The SDK's `export_plugin!` macro emits:
  ```rust
  #[repr(transparent)]
  pub struct SyncVTablePtr(pub *const FFIPluginVTable);
  unsafe impl Sync for SyncVTablePtr {}

  #[unsafe(no_mangle)]
  pub static HEXING_PLUGIN_VTABLE: SyncVTablePtr = SyncVTablePtr(&__HEXING_VTABLE);
  ```
  guaranteeing identical C-ABI pointer layout and preventing accidental direct-struct export segfaults.
- **Zero-UB FFI Memory Ownership:**
  - `manifest` fields (`plugin_id`, `plugin_name`, `plugin_description`, `panes`, `mcp_tool_json_schema`): `'static` pointers via `FFISlice::from_static_str` (host never frees manifest slices).
  - `get_pane_line`, `get_agent_representation`, `invoke_tool`: Always return heap-owned `Box<[u8]>` slices allocated inside the plugin and freed exclusively by the plugin's own `free_slice` trampoline (`FFISliceGuard` on host). Zero cross-allocator mismatch, zero dangling buffer pointers, zero aliasing UB under reentrancy.
  - Every `extern "C"` trampoline validates non-null pointers (returning `FFIStatus::INVALID_ARG`), catches unwinds via `std::panic::catch_unwind` (returning `FFIStatus::PANIC`), and uses zero `.unwrap()`/`.expect()`.

---

## 2. Host `PluginSlicePolicy` Contract (3-Modality Parity)

Currently:
- CLI `hexing-unit plugin <plugin> <tool> <file>` defaults to reading `[0, min(file_size, 1 MiB))` (capped by `max_read_bytes`).
- MCP `invoke_dynamic_plugin_tool` defaults (when `offset` and `length` are omitted) to `slot.active_viewport_bytes()`, which is only `cols * rows` (~512 bytes) — too small for full binary triage tools (`inspect`, `sections`, `entropy`, `strings`, `va_to_offset`) whose ELF section headers or PE imports live past offset 512!

**Clean Architectural Fix (100% Backwards-Compatible):**
- Add `PluginSlicePolicy` enum in `src/plugin_tools.rs`:
  - `Viewport` (default — preserves exact behavior for cursor-local tools & all existing tests)
  - `FileHead` (when `offset` and `length` are both omitted in MCP, reads `[0, min(file_size, mcp_config.max_read_bytes))` via `engine.read_slot_slice`, SIGBUS-safe & RAM-capped; if the user passes explicit `offset` or `length`, honors those verbatim!)
- Parsed from optional `"slice_policy": "file_head" | "viewport"` on each tool entry in `mcp_tool_json_schema`, and stripped alongside `human_hint`/`agent_hint` before exporting JSON Schema to MCP clients.
- Note: `slice_policy` also informs `invoke_tool` whether the returned slice starts at `base_offset = 0` or `cursor_offset`; every `file_inspector` tool transparently reports `base_offset` and `slice_bytes` (and adds `base_offset` when reporting absolute file offsets if invoked on a sub-slice!).

---

## 3. Plugin #1 (`plugin.file_inspector`) Functional & Tool Contracts

### Identity & Viewport Panes
- **Plugin ID:** `plugin.file_inspector`
- **Display Name:** `File Inspector`
- **TUI / MCP Viewport Panes (3 panes):**
  1. `category` (`Fixed(12)`, `Header`) — `Format`, `Arch`, `Entry`, `Section`, `Entropy`, `Crypto`, `String`
  2. `location` (`Fixed(18)`, `Header`) — hex offset / range / VA (`0x00000000`, `0x1000+0x400`)
  3. `detail` (`Proportional(1)`, `Content`) — sanitized human-readable triage summary
- **`calculate_cols`:** Returns `2048` (clamped reasonably), so a 20–32 row TUI viewport passes `40–64 KiB` to `transform`, giving humans an immediate triage dashboard on pressing `v` -> `File Inspector`. When the user scrolls (`start_offset > 0`), `transform` uses `start_offset / cols` as a clean line-scroll offset into the generated triage rows (or inspects the sub-slice if larger). Wait — let's think carefully!
  - If `start_offset > 0` in `PluginTuiView`: `FileEngine::transform_active_view` passes `bytes` starting at `start_offset`! If `start_offset > 0`, `bytes` no longer starts at byte 0 of the file, so ELF/PE headers at offset 0 wouldn't be in `bytes` if we scrolled `start_offset`!
  - **Smart Handling:** When `start_offset == 0`, render full file triage (Format + Container + Sections + Entropy + Crypto + Strings). When `start_offset > 0`, clearly report `Window @ 0x{start_offset:x} ({len}B)` + window magic check (catches embedded payloads like ZIP/PNG/ELF carved mid-file!) + window Shannon entropy + window crypto hits + window strings! That turns scrolling in TUI `File Inspector` mode into a **live sliding-window carved-payload & entropy scanner** across 10 GiB files!

### Exported 3-Modality Tools (all `slice_policy: "file_head"`)

All tools return clean JSON objects (auto-encoded to canonical Pure-TOON v4.4 by MCP, pretty/raw JSON in CLI) with semantic field order (`preserve_order` enabled on `serde_json`!):

1. **`inspect`** — One-shot RE triage summary
   - Args: `{}` (`additionalProperties: false`)
   - Returns: `format`, `mime`, `slice_offset`, `slice_bytes`, `container` (`kind`, `arch`, `bits`, `endian`, `file_type`, `entry_point`, `is_pie`, `is_stripped`, `section_count`, `segment_count`, `import_count`, `export_count`, `parse_warning`), `entropy` (`overall`, `classification`, `high_entropy_windows`), `crypto_hits` (count + names), `string_sample_count`.
2. **`sections`** — Detailed container sections, segments, imports & exports
   - Args: `{ "include_symbols": bool (default true), "max_symbols": int (1..=512, default 64) }`
   - Returns: `format`, `slice_offset`, `slice_bytes`, `parse_warning`, `sections[]` (`name`, `file_offset`, `file_size`, `va`, `vsize`, `perms`, `entropy`), `segments[]` (`kind`, `file_offset`, `file_size`, `va`, `vsize`, `perms`), `imports[]`, `exports[]`, `imports_truncated`, `exports_truncated`.
3. **`va_to_offset`** — Bidirectional VA <-> file-offset translator
   - Args: `{ "va": integer|string (optional), "file_offset": integer|string (optional) }` (exactly one required!)
   - Supports hex strings (`"0x401000"`) and decimal integers via SDK `parse_offset_or_size`.
   - Resolves against ELF `PT_LOAD` segments first (works even on stripped ELF binaries with zero section headers!) + section metadata (ELF/PE/Mach-O) for section name & permissions.
   - Returns: `direction`, `input`, `mapped`, `found`, `section`, `segment_perms`, `offset_in_section`, `remaining_in_section`, `note`.
4. **`entropy`** — Sliding-window Shannon entropy & crypto constant detector
   - Args: `{ "window_size": int (64..=65536, default 1024), "max_windows": int (1..=512, default 128), "anomaly_threshold": number (0.0..=8.0, default 7.2) }`
   - Downsamples step stride deterministically if `slice_len / window_size > max_windows` so the entire slice is covered without truncation blindness!
   - Scans for exact byte signatures: `AES_SBOX`, `AES_INV_SBOX`, `SHA256_K_BE`, `SHA256_K_LE`, `MD5_SHA1_IV_LE`, `MD5_SHA1_IV_BE`, `CHACHA20_SIGMA`, `CRC32_IEEE_LE`, `CRC32_IEEE_BE`.
   - Returns: `slice_offset`, `slice_bytes`, `overall_entropy`, `classification`, `window_size`, `stride`, `high_entropy_count`, `windows[]` (`offset`, `len`, `entropy`, `flag`), `crypto_constants[]` (`name`, `offset`, `matched_len`).
5. **`strings`** — Multi-encoding printable string extractor with section tagging
   - Args: `{ "encoding": "all"|"ascii"|"utf16le"|"utf16be" (default "all"), "min_len": int (2..=128, default 4), "max_strings": int (1..=500, default 100), "filter": string (optional, case-insensitive substring) }`
   - Tags every string with its owning section name (if container parsed), sanitizes control/Bidi chars, and caps individual string values at `256` chars (`truncated_value: bool` or `...`).
   - Returns: `slice_offset`, `slice_bytes`, `encoding`, `min_len`, `count`, `truncated`, `strings[]` (`offset`, `encoding`, `len`, `section`, `value`).

---

## 4. Safety, Security, Performance & AST Governance Bounds

- **Zero `.unwrap()` / `.expect()`** in `crates/hexing-plugin-sdk/src/` and `plugins/file_inspector/src/`.
- **Strict Memory & CPU Bounds:**
  - Hard plugin-side slice ceiling `MAX_INSPECT_SLICE_BYTES = 16 * 1024 * 1024` (16 MiB) in addition to host `max_read_bytes` (`1 MiB` default).
  - Hard output caps: `sections <= 512`, `segments <= 256`, `symbols <= 512`, `windows <= 512`, `strings <= 500`, string value `<= 256` chars.
  - O(N) single-pass entropy & string scanning; O(N) crypto signature scanning.
- **Terminal & Bidi Safety:** Every section name, symbol name, and extracted string passed through `hexing_plugin_sdk::text::sanitize_terminal_text` before rendering in TUI panes or returning in tool output.
- **Pure Byte-Slice Execution:** Zero filesystem, env-var, or network I/O inside `plugin.file_inspector` (safe on untrusted binaries, mmap, pread, snapshot, and future `derived://` buffers).
- **AST Governance Budget:** Root `src/` edits are tiny (`src/abi.rs` shrinks via re-export; `src/plugin_tools.rs` adds ~18 lines; `src/mcp_tools.rs` adds ~12 lines), preserving 0 AST governance violations and small cohesive functions across all new workspace crates too.

---

## 5. Verification Plan (Step 6 Live E2E)

1. Unit & integration tests inside `hexing-plugin-sdk` and `hexing-plugin-file-inspector` (real host ELF binary `target/debug/hexing-unit`, synthetic ELF64/PE32+/Mach-O/PNG/ZIP/SQLite headers, truncated ELF, malicious oversized ELF header counts, embedded AES S-box + SHA-256 K + ChaCha20 + high-entropy PRNG block, ASCII + UTF-16LE + UTF-16BE + Bidi `U+202E` strings, VA<->offset round-trip including stripped `PT_LOAD`).
2. Compile `libhexing_plugin_file_inspector.so` (`cargo build --release -p hexing-plugin-file-inspector`) and load it via `--plugin-dir` into the compiled `target/release/hexing-unit` across ALL 3 MODALITIES:
   - **CLI:** `hexing-unit --plugin-dir ... plugins`, `hexing-unit --plugin-dir ... plugin plugin.file_inspector inspect target/release/hexing-unit`, `sections`, `va_to_offset`, `entropy`, `strings`, and `dump --view plugin.file_inspector`.
   - **MCP:** Live stdio `--mcp --plugin-dir ...`: verify all 5 `plugin_file_inspector__*` tools appear in `tools/list` immediately (always-visible!), invoke `inspect`/`sections`/`va_to_offset`/`entropy`/`strings` on a real ELF binary + synthetic crypto/strings fixture with zero manual `offset`/`length` args (proving `slice_policy: "file_head"`!), plus `set_view_mode("plugin.file_inspector")` + `read_viewport`.
   - **TUI PTY:** Launch `hexing-unit --plugin-dir ... <elf_binary>`, press `v`, select `File Inspector`, verify 3-pane triage dashboard renders cleanly without panics or clipping, scroll down, switch back to Hex, exit cleanly (`rc=0`).
