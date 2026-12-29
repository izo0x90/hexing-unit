# Stage 4A Design & Contract Plan: C-ABI v3 `FFIByteSource` (`read_at`) & Full-Scale Plugin Random Access

> **North Star Alignment:** Every dynamic C-ABI `.so` plugin (`file_inspector`, `disassembler`, `struct_lens`, and future third-party plugins) must inherit the exact same 10 GiB-scale, SIGBUS-safe, bounded-memory `FileBacking` (`HeapSnapshot` / `Mmap` / `PagedPread` / `derived://`) random access as the core engine — **never** copying multi-megabyte contiguous slices across FFI or truncating ELF/PE/Mach-O metadata at 1 MiB.

---

## 1. Root Cause & Architectural Principle

In `HEXING_ABI_VERSION = 2`, both `transform` and `invoke_tool` only pass a single contiguous `(bytes_ptr, bytes_len, offset)` slice pre-read by the host. Because the host must bound contiguous pre-reads to avoid OOM (`FileHead` ceiling = 1 MiB), any binary larger than 1 MiB whose metadata lives beyond offset 1 MiB (e.g., ELF `e_shoff` section header tables, `.shstrtab`, `.dynsym`/`.dynstr`, PE `.rdata` import/export directories, Mach-O `__LINKEDIT`, or `struct_lens` absolute file pointers) loses metadata.

**Proper architectural fix (zero workarounds):**
- Upgrade the C-ABI to **`HEXING_ABI_VERSION = 3`** by passing a stack-scoped, SIGBUS-safe, budget-enforced **`FFIByteSource`** (`total_len: u64` + `read_at(ctx, file_offset, out_ptr, out_len, out_read) -> FFIStatus`) backed directly by [`BackingReadHandle`](file:///home/agent/demo/hexing-unit/src/backing.rs).
- Keep the existing `(bytes_ptr, bytes_len, offset)` primary slice parameter alongside `source: *const FFIByteSource`:
  - **Viewport `transform`**: `bytes` is the visible viewport slice (zero-copy fast path for simple plugins and TUI rendering); `source` provides optional bounded random access (e.g. `disassembler` reading ELF header at `0x0` to resolve exact VA at cursor `0x250000`, or `file_inspector` reading `e_shoff` at 4 GiB).
  - **`invoke_tool`**: `bytes` + `offset` carry the initial or user-explicitly-scoped slice; `source` provides full-file bounded random access (`0..total_len`) for container metadata, pointer dereferencing, and chunked streaming scans.

---

## 2. Exact C-ABI v3 Contract (`crates/hexing-plugin-sdk/src/abi.rs` & `src/lib.rs`)

### 2.1 `FFIByteSource` Layout (`#[repr(C)]`)
```rust
pub const HEXING_ABI_VERSION: u32 = 3;

pub type FFIReadAtFn = unsafe extern "C" fn(
    ctx: *const std::ffi::c_void,
    file_offset: u64,
    out_ptr: *mut u8,
    out_len: u64,
    out_read: *mut u64,
) -> FFIStatus;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct FFIByteSource {
    /// Opaque host context pointer valid strictly during the enclosing FFI call.
    pub ctx: *const std::ffi::c_void,
    /// Exact logical byte length of the backing file or derived slot.
    pub total_len: u64,
    /// Optional host-supplied positional read callback (`None` => no random-access backing).
    pub read_at: Option<FFIReadAtFn>,
    /// Bitflags communicating host invocation intent (e.g., `BYTE_SOURCE_FLAG_EXPLICIT_RANGE`).
    pub flags: u64,
}
```
- **Exact ABI layout:** `size_of::<FFIByteSource>() == 32`, `align_of == 8`, offsets `0, 8, 16, 24` (verified in `test_abi_struct_layouts_and_field_offsets`).
- **`flags` bit 0 (`BYTE_SOURCE_FLAG_EXPLICIT_RANGE = 1 << 0`):**
  - `0`: Host invoked tool with default policy (no explicit user `--offset`/`--length`). Full-file metadata parses via `source` across `0..total_len`, and streaming scans (`entropy`, `strings`, `find_prologues`) scan from `offset` up to their own bounded scan budget over `source`.
  - `1`: Caller explicitly specified `offset` and/or `length` (e.g. CLI `--offset 0x446fb0 --length 150` or MCP `offset`/`length`). Scan tools (`entropy`, `strings`, `find_prologues`) strictly stay within `[offset, offset + bytes.len())` (using `bytes` directly), while container metadata helpers may still consult `source` at `0x0`..`e_shoff` for accurate VA/section tagging!
- **Additional `FFIStatus` code:**
  - `FFIStatus::BUDGET_EXCEEDED = Self(4)` — distinct from `FFIStatus::ERROR` (I/O / stale / truncation) so plugins can distinguish budget exhaustion from corrupted files and report accurate diagnostics.

### 2.2 VTable Changes (`FFIPluginVTable`)
- `transform` gains one trailing parameter: `source: *const FFIByteSource` (nullable; null means no random-access backing attached).
- `invoke_tool` gains one trailing parameter: `source: *const FFIByteSource` (nullable).
- `VTABLE_FN_SLOT_COUNT` remains `12` (same number of function pointers, `size_of::<FFIPluginVTable>() == 104`).
- Loader strictly requires `vtable.abi_version == HEXING_ABI_VERSION` (`3`), rejecting stale v2 `.so` binaries cleanly with a clear load warning.

### 2.3 Safe Rust SDK Wrapper (`ByteSource<'a>`)
In `crates/hexing-plugin-sdk/src/byte_source.rs` (zero `unsafe` exposed to plugins):
```rust
#[derive(Copy, Clone)]
pub struct ByteSource<'a> {
    raw: Option<FFIByteSource>,
    _marker: PhantomData<&'a ()>,
}
```
- Lifetime `'a` is tied directly to the FFI trampoline stack frame (`TransformContext<'a>` and `ToolContext<'a>`), making it **compile-time impossible** for `#![deny(unsafe_code)]` plugins to store `ByteSource<'a>` in `self` across calls.
- Safe methods:
  - `pub fn is_available(&self) -> bool`
  - `pub fn total_len(&self) -> u64`
  - `pub fn is_explicit_range(&self) -> bool`
  - `pub fn read_at(&self, file_offset: u64, dst: &mut [u8]) -> Result<usize, ByteSourceError>` (handles short reads cleanly; returns `Ok(0)` at EOF or empty `dst`; maps `BUDGET_EXCEEDED` vs `IO/Stale` errors cleanly)
  - `pub fn read_exact_at(&self, file_offset: u64, dst: &mut [u8]) -> Result<(), ByteSourceError>` (loops on partial reads up to a bounded iteration cap, returns `UnexpectedEof` if short)
  - `pub fn read_vec_at(&self, file_offset: u64, len: usize, cap: usize) -> Result<Vec<u8>, ByteSourceError>` (enforces `len <= cap`, uses `try_reserve_exact` for OOM safety, returns actual bytes read up to EOF)
- **Trait update on `HexingPlugin`:**
  - `TransformContext<'a>` adds `pub source: ByteSource<'a>`.
  - `invoke_tool(&self, ctx: ToolContext<'_>) -> Result<String, String>` where:
    ```rust
    pub struct ToolContext<'a> {
        pub bytes: &'a [u8],
        pub offset: u64,
        pub tool_name: &'a str,
        pub args_json: &'a str,
        pub source: ByteSource<'a>,
    }
    ```
  - All 3 workspace plugins are updated atomically in lockstep.

---

## 3. Host-Side Implementation (`src/plugin_source.rs`, `src/plugin.rs`, `src/plugin_tools.rs`, `src/transformer.rs`, `src/engine.rs`, `src/mcp_tools.rs`, `src/cli.rs`)

### 3.1 `HostByteSourceCtx` (New focused module `src/plugin_source.rs`, ~120 eSLOC)
Stack-allocated per FFI call (zero heap allocations):
```rust
pub struct HostByteSourceCtx<'a> {
    handle: &'a BackingReadHandle,
    total_len: u64,
    max_single_read: usize,
    max_total_bytes: u64,
    max_calls: u64,
    bytes_read: AtomicU64,
    call_count: AtomicU64,
    flags: u64,
}
```
- **Budget constants (single source of truth in `src/plugin_source.rs`):**
  - **Viewport `transform` profile (interactive TUI 60fps):** `max_single_read = 256 KiB`, `max_total_bytes = 2 MiB`, `max_calls = 128`.
  - **Tool `invoke_tool` profile (MCP / CLI analysis):** `max_single_read = 4 MiB`, `max_total_bytes = 32 MiB`, `max_calls = 4096`.
- **`extern "C" fn host_read_at(...) -> FFIStatus`:**
  1. Wraps entire body in `catch_unwind(AssertUnwindSafe(...))` -> returns `FFIStatus::PANIC` on any unexpected unwind (never unwinds across `extern "C"`).
  2. Validates `ctx != null`, `out_read != null`; writes `0` to `*out_read` first.
  3. If `out_len == 0` -> returns `FFIStatus::OK`.
  4. Validates `out_ptr != null` and `out_len <= isize::MAX as u64`.
  5. Atomically checks/increments `call_count` against `max_calls` (`fetch_update`) -> returns `FFIStatus::BUDGET_EXCEEDED` if exhausted.
  6. If `file_offset >= total_len` -> returns `FFIStatus::OK` with `*out_read = 0`.
  7. Computes `remaining_budget = max_total_bytes.saturating_sub(bytes_read)`. If `remaining_budget == 0` -> returns `FFIStatus::BUDGET_EXCEEDED`.
  8. Computes `req_len = out_len.min(max_single_read as u64).min(remaining_budget).min(total_len - file_offset) as usize`.
  9. Calls `ctx.handle.read_at_guarded(file_offset, dst_slice)`:
     - Checks `Mmap` freshness / truncation (`guard_before_read_shared`), automatically falling back to `pread` if revoked -> **100% SIGBUS immune**!
     - On `Ok(n)`: atomically adds `n as u64` to `bytes_read`, writes `n as u64` to `*out_read`, returns `FFIStatus::OK`.
     - On `Err(_)`: returns `FFIStatus::ERROR`.
- **Zero-Allocation TUI Guarantee:**
  - `HostByteSourceCtx` borrows `&BackingReadHandle` directly on the stack -> **0 heap allocations** per frame.
  - Note on `FileBacking::read_handle()`: verify whether `read_handle()` allocates or clones an `Arc` — `Arc::clone` does 0 heap allocations, and we will verify `tests/zero_allocation_steady_state.rs` remains strictly **0 allocations**.

### 3.2 `ViewTransformer` Seam (`src/transformer.rs`, `src/engine.rs`, `src/engine_cross_slot.rs`, `src/cli.rs`)
- Add default method on `ViewTransformer`:
  ```rust
  #[allow(clippy::too_many_arguments)]
  fn transform_with_source(
      &mut self,
      bytes: &[u8],
      cols: usize,
      start_offset: u64,
      cursor_offset: u64,
      matches: &[SearchMatch],
      active_match_idx: Option<usize>,
      source: Option<&BackingReadHandle>,
  ) -> Result<()> {
      let _ = source;
      self.transform(bytes, cols, start_offset, cursor_offset, matches, active_match_idx)
  }
  ```
- `PluginTransformer` overrides `transform_with_source` to construct a stack `HostByteSourceCtx::for_viewport(handle)` and pass `&ffi_source` to `vtable.transform`.
- `FileEngine::transform_active_view`, `render_slot_agent_view` (MCP), and `cli::run_dump_with_plugin_view` pass the slot's `BackingReadHandle` into `transform_with_source`.

### 3.3 `PluginSlicePolicy` & Stateless Tools (`src/plugin_tools.rs`, `src/mcp_tools.rs`, `src/cli.rs`)
- Add **`PluginSlicePolicy::None`** (`"none"`):
  - Used by stateless tools like `plugin.struct_lens.validate_schema`.
  - `build_mcp_input_schema` does **not** inject `slot_id`/`offset`/`length` when `slice_policy == None`.
  - MCP and CLI skip file/slot reading completely and invoke with `bytes = &[]`, `offset = 0`, `source = None`!
  - In CLI `hexing-unit plugin plugin.struct_lens validate_schema --arg schema=...`, `<FILE>` remains accepted (optional/ignored or still supported if provided so existing CLI invocations don't break!). Let's keep `<FILE>` optional when `policy == None` OR keep `<FILE>` working when provided! (Specifically: make `<FILE>` `Option<PathBuf>` in CLI `PluginToolArgs`, required unless `policy == PluginSlicePolicy::None` — 100% backwards-compatible AND ergonomic!)
- For `FileHead`, `CursorSlice`, and `Viewport` in both **MCP** (`src/mcp_tools.rs`) and **CLI** (`src/cli.rs`):
  - Obtain `BackingReadHandle` from the target slot (MCP) or opened `FileBacking` (CLI).
  - Pre-read the primary slice:
    - When `explicit_offset.is_some() || explicit_len.is_some()`: read `[offset, offset + requested_len)` (bounded by ceiling) and attach `HostByteSourceCtx::for_tool(&handle, true /* explicit_range */)`.
    - When `FileHead` with NO explicit offset/length: read a lightweight head slice (`min(file_size, 64 KiB)` — or `256 KiB` — instead of unconditionally copying 1 MiB upfront!) and attach `HostByteSourceCtx::for_tool(&handle, false)` so plugins pull ONLY what they actually need from `0..total_len` via `read_at`!
    - When `CursorSlice` / `Viewport`: read cursor/viewport slice as before and attach `HostByteSourceCtx::for_tool(&handle, explicit_offset.is_some() || explicit_len.is_some())`.
  - **Freshness / Pinned-region note:** On MCP/CLI, `read_handle()` reflects the slot's live `FileBacking` (and checks external truncation via `read_at_guarded`). Before invoking any tool on a slot in MCP, call `refresh_backing_if_needed` (already done by `read_slot_slice` / `prepare_slot_for_plugin_read`) so `total_len` is fresh.

---

## 4. Per-Plugin Upgrades (Full-Scale, Zero-Workaround)

### 4.1 `plugin.file_inspector`
1. **Scatter-Read Container Parser (`plugins/file_inspector/src/container_source.rs` — new focused module to respect AST eSLOC limits!):**
   - `parse_container_from_source(bytes: &[u8], source: ByteSource<'_>, opts: ParseOptions) -> ContainerInfo`:
     - If `!source.is_available()` or `source.total_len() <= bytes.len() as u64` (whole file already in `bytes`): delegate directly to existing `parse_container_with_options(bytes, opts)` (zero regressions!).
     - Otherwise (large file > initial slice):
       - **ELF32 / ELF64:**
         1. Read 64B header at `0x0` -> `Elf::parse_header` + validate caps (`MAX_ELF_PHNUM = 1024`, `MAX_ELF_SHNUM = 4096`).
         2. Read program headers at `e_phoff` (`e_phnum * phentsize`, capped at `256 KiB`) -> `ProgramHeader::parse` -> full `segments`, `NX`, `RELRO` base, `PT_INTERP` (read at `p_offset`, capped 256B), `PT_DYNAMIC` (read up to `256 KiB` to check `DT_BIND_NOW`/`DT_FLAGS`/`DT_FLAGS_1` for exact `full` vs `partial` RELRO!).
         3. Read section header table at `e_shoff` (even at 4 GiB! Handling extended `e_shnum == 0` via `shdr[0].sh_size`, capped at `MAX_ELF_SHNUM = 4096`, `256 KiB`) -> `SectionHeader::parse`.
         4. Read `.shstrtab` (handling extended `e_shstrndx == SHN_XINDEX` via `shdr[0].sh_link`, capped at `2 MiB`) -> resolve every real section name!
         5. Compute per-section Shannon entropy (when `opts.compute_section_entropy`) via streaming 32 KiB `read_at` histogram (`[u64; 256]`) within a `4 MiB` cumulative entropy budget across sections!
         6. When `opts.parse_symbols`:
            - Check presence of non-empty `SHT_SYMTAB` section for exact `is_stripped` (`Some(false)` if `SHT_SYMTAB` has entries, `Some(true)` otherwise).
            - Locate `SHT_DYNSYM` + linked `.dynstr` (capped at `2 MiB` each; max `16,384` dynsym entries scanned) -> parse with `goblin::elf::sym::Sym::parse` -> populate `imports` (`st_shndx == 0`, named) and `exports` (`st_shndx != 0`, `STB_GLOBAL`/`STB_WEAK`, named) up to `MAX_SYMBOLS = 512`!
       - **PE32 / PE32+:**
         1. Read DOS header `0..64` -> `e_lfanew` -> read COFF + Optional Header + Section Table (`<= 64 KiB` at `e_lfanew`) -> full `arch`, `bits`, `entry_point`, `image_base`, `pe_size_of_headers`, `aslr`, `nx`, `is_pie`, and all `sections` (with streaming budgeted entropy).
         2. When `opts.parse_symbols`: translate Import Directory RVA & Export Directory RVA via parsed section table -> read bounded directory tables (`<= 256 KiB` each) via `read_at` -> extract real PE `imports` (`DLL!Func` / DLL names) and `exports` even when `.rdata` sits past 1 MiB!
       - **Mach-O 32/64 & Universal Fat:**
         1. Read header + `sizeofcmds` (capped at `512 KiB`) via `read_at` -> parse segments, sections, `LC_MAIN`/`LC_UNIXTHREAD` entry point, `LC_LOAD_DYLIB` imports, and `LC_SYMTAB` stripped status regardless of file size!
       - **Unix `ar` Archive:**
         1. Walk member headers via `read_at` jumps (`off + 60 + size` rounded to even, up to `MAX_ARCHIVE_MEMBERS = 256`) -> instant member listing on multi-GiB `.a` archives!
2. **Streaming `entropy` & `strings` over `ByteSource`:**
   - When `source.is_available() && !source.is_explicit_range()`:
     - Stream in `64 KiB` chunks with overlap (for strings straddling chunk boundaries, capped at `MAX_STRING_LEN = 256` overlap; exact block alignment for entropy windows & 128B overlap for crypto constant scanning!) across `[offset, min(total_len, offset + scan_budget))`:
       - `inspect`: `scan_budget = 2 MiB` (fast front-door triage).
       - `entropy`: `scan_budget = 16 MiB` (default `max_windows` lowered from `128` -> `32` for leaner TOON, still user-configurable up to `512`).
       - `strings`: `scan_budget = 16 MiB` (stops immediately once `max_strings` hits are collected!).
     - Report `file_size`, `slice_bytes` (actual bytes scanned), and `scan_truncated: bool` honestly in the DTO!
   - When `source.is_explicit_range()` (or `!source.is_available()`):
     - Scan strictly `ctx.bytes` (honoring user's explicit `--offset`/`--length`), while STILL passing `source` to `parse_container_from_source` so VA & section tags are 100% accurate even for an explicit tail slice at `0x446fb0`!
3. **TUI `File Inspector` View (`view.rs`):**
   - Uses `ctx.source` via `parse_container_from_source` so switching to `File Inspector` in TUI on a 4.5 MiB or 1 GiB ELF displays **every section, entry point, hardening flag, and symbol count** cleanly!

### 4.2 `plugin.disassembler`
1. **Scatter-read container detection (`detect_container_from_source`):**
   - Reads ELF header + phdrs + shdrs (`.text` / `SHF_EXECINSTR` sections at ANY offset!), PE headers + executable sections, or Mach-O load commands via `ByteSource`!
   - Fixes `detect_arch` & `find_prologues` on >1 MiB binaries where `.text` or `e_shoff` lies past 1 MiB.
   - Fixes TUI `Disassembler` view & `disasm_at`/`basic_blocks` at arbitrary offsets (e.g., cursor at `0x250000`): reads container header at `0x0` via `ByteSource` to auto-detect architecture and map `offset -> exact real VA` (eliminating `va_source: file_offset` fallback on large ELFs)!
2. **`find_prologues` via `ByteSource`:**
   - When `!source.is_explicit_range()`, streams each discovered executable region via `ByteSource` in `64 KiB` chunks (capped at `4 MiB` total scan) instead of requiring all executable regions to fit in a 1 MiB head buffer.

### 4.3 `plugin.struct_lens`
1. **Full-file pointer/offset reads via `ByteSource`:**
   - In `eval.rs`, when a field specifies an explicit `offset` (e.g. `base: "file"`, `base: "start"`, or `offset_field`) that targets outside `ctx.bytes`, read the target bytes via `ByteSource::read_at` (bounded by `MAX_TOTAL_DECODED_BYTES`)!
   - Keeps sequential evaluation fast over `ctx.bytes` and seamlessly switches to `ByteSource` for out-of-slice jumps (e.g., following ELF `e_shoff` or ZIP central directory pointers in a 10 GiB file!).
2. **Polish items from today's blind-agent audit:**
   - Set `"slice_policy": "none"` on `validate_schema` (removes unused `slot_id`/`offset`/`length` from MCP schema).
   - Add a crisp 2-line DSL quick-reference to `validate_schema` & `apply_schema` descriptions (`types: u8..u64/i8..i64/f32/f64/bytes/cstr/utf8/utf16le/utf16be/array/struct/padding; keys: name, type, count, count_field, endian, display, expect, when, offset`).
   - Add `#[serde(skip_serializing_if = "Option::is_none")]` (and skip false/empty defaults) on `FieldSpec`/`StructSchema` so `list_templates(template_id=...)` produces compact, token-efficient `schema_json` instead of 20 `null` keys per field!

### 4.4 Core CLI / MCP Small Polish Items (from today's run)
- **CLI `search` binary `preview`:** Sanitize non-printable/invalid-UTF-8 bytes in `preview` cleanly (matching `ctx_ascii` / printable ASCII) when `mode == hex` or on non-UTF-8 bytes so binary matches never render mojibake (`씽`, `Э`, ``) in TOON/human output.
- **Roadmap doc nit:** Fix `I / Shift+I` -> `i` in `docs/ROADMAP_RE_NEXT_WAVE.md`.

---

## 5. Security, SIGBUS, OOM & AST Governance Budgets

- **Zero `.unwrap()` / `.expect()`** in production `src/`, `crates/hexing-plugin-sdk/src/`, and all 3 `plugins/*/src/`.
- **SIGBUS immunity:** Every `read_at` call routes through `BackingReadHandle::read_at_guarded`, checking `Mmap` length/revocation before reading and downgrading to `pread` on external truncation.
- **OOM / DoS immunity:**
  - Host enforces `max_single_read`, `max_total_bytes`, and `max_calls` atomically inside `HostByteSourceCtx`.
  - Plugins enforce strict header count caps (`MAX_ELF_PHNUM = 1024`, `MAX_ELF_SHNUM = 4096`, `MAX_PE_SECTIONS = 512`, `MAX_SYMTAB_SCAN = 16384`), use `try_reserve_exact` on dynamic reads, and bound all string/table reads (`<= 2 MiB`).
- **ABI safety:** `HEXING_ABI_VERSION` bumped `2 -> 3`; `FFIByteSource` layout verified via `size_of`/`align_of`/`offset_of!` unit tests; `ByteSource<'a>` lifetime prevents dangling `ctx` escape; host `read_at` trampoline catches all panics (`catch_unwind`).
- **AST Governance:** New logic placed in focused modules (`src/plugin_source.rs`, `crates/hexing-plugin-sdk/src/byte_source.rs`, `plugins/file_inspector/src/container_source.rs`) keeping every file well below eSLOC limits and every function `<= 60` eSLOC / `<= 35` stmts / `<= 4` nesting.

---

## 6. Verification Plan
1. **Unit & Integration Tests:**
   - ABI v3 layout tests + stale ABI v2 rejection test.
   - `HostByteSourceCtx` tests: `HeapSnapshot`, `Mmap` (including mid-call external truncation SIGBUS safety!), `PagedPread`, `derived://`, `max_calls` budget, `max_total_bytes` budget, `max_single_read` clamp, EOF short-read behavior, null/invalid pointer rejection.
   - **`file_inspector` > 1 MiB ELF test:** Real/synthetic 3 MiB+ ELF64 with `e_shoff` at `> 2.5 MiB` verifying full sections, `.shstrtab` names, `.dynsym` imports/exports, `is_stripped`, per-section entropy, VA↔offset, and `strings` section tagging!
   - **1 GiB sparse file test** with `PagedPread` + `file_inspector` / `disassembler` / `struct_lens` verifying `< 10 ms` latency and `< 1 MiB` read budget!
   - `disassembler` test: cursor at `> 2 MiB` inside an ELF resolves real arch & exact VA from offset `0x0` via `ByteSource`.
   - `struct_lens` test: pointer field jumping to offset `> 2 MiB` resolves via `ByteSource`; `validate_schema` MCP schema has NO `slot_id`/`offset`/`length`; `list_templates` JSON omits `null`s.
   - `tests/zero_allocation_steady_state.rs`: strictly **0 allocations**.
   - `tests/ast_governance.rs` + `cargo clippy --workspace --all-targets -- -D warnings`.
2. **Live Release E2E (All 3 Modalities):**
   - Rebuild `--release --workspace` (host + all 3 `.so` plugins).
   - Re-run our real 4.48 MiB Rust ELF64 investigation (`firmware_v1.elf`) across **CLI, MCP, and Controlling-PTY TUI**: verify `file_inspector` now returns **all 41 ELF sections, real section names, real imports/exports, and real section-tagged strings** with **zero `parse_warning`**, AND verify on a **1 GiB sparse ELF/blob**!
