# Stage 2B Design & Contract Plan: Plugin #2 (`plugin.disassembler`) + `PluginSlicePolicy::CursorSlice`

> Staff Engineering Gate — Step 2/3 Finalized Plan (hardened against all findings from 3 parallel adversarial plan reviewers: Architecture & Host Contracts, Disassembly/CFG/Arch Correctness, and RE Ergonomics/Parity/Perf).

---

## 1. Mission & Reverse-Engineering Value
Deliver a first-class, multi-architecture, demand-driven Capstone 0.14 disassembler plugin (`plugin.disassembler`) with full 3-modality parity (TUI 4-pane view, CLI `plugin` / `dump --view`, and Pure-TOON v4.4 MCP tools) that works seamlessly on:
1. **Compiled binaries** (ELF32/64 LE/BE, PE32/32+, Mach-O thin 32/64 LE/BE + Universal Fat 32/64) with automatic architecture, ARM/Thumb LSB bit-0 handling, entry-point, and executable code-region detection.
2. **Raw firmware / shellcode / carved `derived://` slices** via explicit `arch` override (`x86_64`, `x86`, `x86_16`, `arm64`, `arm`, `thumb`, `riscv64`, `riscv32`, `mips32`, `mips32be`, `mips64`, `mips64be`, plus common aliases `amd64`, `aarch64`, `i386`, `rv64`, `rv32`, `mips`, `mipsbe`) and optional `base_va` relocation (explicitly defined as the virtual address of `bytes[0]` / `slice_offset`).
3. **Agentic RE workflows**: one-shot `detect_arch` -> `find_prologues` -> `disasm_at` -> `basic_blocks` local CFG recovery with strict OOM/CPU bounds, flat Pure-TOON tabular payloads, and zero address lies.

---

## 2. Host Architectural Prerequisite: `PluginSlicePolicy::CursorSlice`
### Root Problem
- `PluginSlicePolicy::Viewport` passes `(active_viewport_bytes(), cursor_offset)` (preserved for backward compatibility with `tests/mcp_protocol.rs`). When `cursor_offset != viewport_start_offset`, `bytes[0]` comes from `viewport_start_offset` while `offset == cursor_offset`, causing a misaligned address lie for instruction/struct decoders.

### Clean Single-Source-of-Truth Host Implementation
1. **`src/plugin_tools.rs`:**
   - Add `PluginSlicePolicy::CursorSlice` (`"cursor_slice"`).
   - `validate_mcp_tool_schema` accepts `"viewport" | "file_head" | "cursor_slice"` and updates error message to list all three.
   - `resolve_plugin_slice_bounds(configured_max_read_bytes, PluginSlicePolicy::CursorSlice)` returns `(clamped_cfg, clamped_cfg)` (default `64 KiB` bounded by `--max-read-bytes`, never 4 KiB which truncates `basic_blocks`, and never exceeding `HARD_MAX_MCP_READ_BYTES`).
2. **`src/engine_cross_slot.rs` (on `AppEngine`):**
   - Add `pub fn resolve_slot_cursor_offset(&mut self, slot_id: Option<SlotId>) -> Result<u64>`:
     - Computes `is_focus = slot_id.is_none() || slot_id == self.slots.focus_id()`.
     - When `is_focus`, calls `self.sync_focus_slot_metadata()` first.
     - Resolves target slot via `self.slots.resolve_target_mut(slot_id)?` (returns `Err(Error::NoFileDataLoaded)` cleanly when no file is open).
     - Calls `slot.check_freshness()?` and clamps `cursor_offset` to `[0, file_size.saturating_sub(1)]` (0 if empty), syncing both `slot.cursor_offset` and `self.cursor_offset` (if `is_focus`).
3. **`src/mcp_tools.rs` (`read_bytes_for_plugin_tool`):**
   - When `policy == PluginSlicePolicy::CursorSlice`:
     - If `explicit_offset` is `Some(off)`, use `off`; otherwise resolve exact `cursor_offset` via `self.engine.resolve_slot_cursor_offset(slot_id)?` — **even when `explicit_len` is `Some(_)`** (never defaulting to `0`!).
     - Default length is `policy_default_len` (`clamped_cfg`) when `explicit_len` is `None`.
     - Validate `len <= ceiling`, then read via `self.engine.read_slot_slice(slot_id, offset, len, ceiling)?` (SIGBUS-safe, freshness-checked, pinned-slice fast-path).
     - Guarantee `slice.offset == resolved_offset` (or clamped empty slice at EOF).
4. **`src/cli.rs` & `src/main.rs` (`plugin` subcommand):**
   - Resolve `matched_spec` FIRST inside `run_plugin_tool_command` (taking `configured_max_read_bytes: usize` instead of pre-baked `FileHead` ceiling), then call `resolve_plugin_slice_bounds(configured_max_read_bytes, spec_policy)` so CLI honors `CursorSlice` (`64 KiB` default) vs `FileHead` (`1 MiB` default) identically to MCP.

---

## 3. Workspace & Crate Layout
- New crate: `plugins/disassembler/` (`name = "hexing-plugin-disassembler"`, `crate-type = ["cdylib", "rlib"]`), registered in root `Cargo.toml` `[workspace].members`.
- Dependencies:
  - `hexing-plugin-sdk = { path = "../../crates/hexing-plugin-sdk" }`
  - `capstone = { version = "0.14", default-features = false, features = ["full", "std", "arch_x86", "arch_arm", "arch_arm64", "arch_riscv", "arch_mips"] }`
  - `serde = { version = "1.0", features = ["derive"] }`
  - `serde_json = { version = "1.0", features = ["preserve_order"] }` (deterministic Pure-TOON key ordering)
- **Thread-safety (`Send + Sync`):** `capstone::Capstone` is `Send` but `!Sync`. `DisassemblerPlugin` NEVER stores a bare `Capstone` and NEVER uses `unsafe impl Sync` or `thread_local!`. Tool calls build a local `Capstone` per call; `view.rs` caches only immutable decoded display rows behind a `Mutex<ViewCache>`.

### Module Decomposition (AST Governance: <= 1000 eSLOC/file, <= 60 eSLOC/fn, <= 35 stmts/fn, <= 4 nesting)
1. `plugins/disassembler/src/arch.rs`:
   - `ArchKind` (12 variants) + `ArchKind::parse` (canonical + aliases: `amd64`, `aarch64`, `i386`, `rv64`, `rv32`, `mips`, `mipsbe`), `as_str`, `insn_align` (`1` x86*, `2` Thumb / RISC-V-C, `4` ARM32/ARM64/MIPS), `max_insn_bytes`, `is_x86`, `is_mips`, `is_thumb`, `build_capstone(arch, syntax, detail)`:
     - RISC-V enables `.extra_mode([arch::riscv::ArchExtraMode::RiscVC].into_iter())`.
     - `set_syntax` is ONLY called on x86 architectures; explicit `"intel"`/`"att"` on non-x86 is rejected with a clear validation error; omitted syntax on non-x86 reports `syntax: "default"`.
     - `detail` passed explicitly (`true` for `disasm_at`/`basic_blocks`, `false` for `find_prologues` verifier).
     - `set_skipdata(false)` ALWAYS (see `decode.rs` manual skip-data loop below).
   - `CodeRegion { name, file_offset, va, size }` + `DetectedContainer { format, arch, arch_source, bits, endian, entry_va, entry_file_offset, thumb_entry, code_regions, warning }`.
   - Bounded, zero-copy manual container parsers (`MAX_PHDRS = 256`, `MAX_SECTIONS = 128`, `MAX_MACHO_CMDS = 512`, `MAX_FAT_ARCHS = 32`, `MAX_CODE_REGIONS = 32`):
     - **ELF32/64 LE/BE:** Checked stride (`e_phentsize >= 32/56`, `e_shentsize >= 40/64`), extended numbering (`PN_XNUM` / `SHN_XINDEX`), stripped-ELF `PT_LOAD` (`PF_X`, strictly checking `p_filesz` NOT `p_memsz`), `ET_REL` `SHF_EXECINSTR` fallback, ARM `e_entry & 1 == 1` -> `ArchKind::Thumb` (masking bit 0 before VA translation), ARM BE warning.
     - **PE32/32+:** `section_table_off = e_lfanew + 4 + 20 + SizeOfOptionalHeader` (checked), filter `PointerToRawData == 0 || SizeOfRawData == 0`, effective span `min(vsize_or_raw, raw_size)`, header-resident entry point fallback (`rva < SizeOfHeaders`), `IMAGE_FILE_MACHINE_ARMNT (0x01C4)` -> `Thumb`.
     - **Mach-O thin 32/64 LE/BE & Universal Fat 32/64:** Java `.class` (`0xCAFEBABE`) disambiguation (require `1 <= nfat_arch <= MAX_FAT_ARCHS` + valid first arch offset/size and Mach-O magic check if in-slice), `FAT_MAGIC` + `FAT_MAGIC_64` (BE headers), `fat_slice_offset` added via `checked_add` to all thin offsets/regions/entry, reject `cmdsize < 8` or overflow, distinct `LC_MAIN` (`entryoff` file offset -> VA via segment) vs `LC_UNIXTHREAD` (`entry_va` -> file offset via segment).
   - Bounded prologue heuristic fallback when `arch == "auto"` on raw/non-zero slices (`arch_source`: `"container_header" | "prologue_heuristic" | "default_x86_64" | "explicit"`).
2. `plugins/disassembler/src/decode.rs`:
   - `DecodedInsn` (`offset`, `va`, `len`, `bytes_hex`, `mnemonic`, `operands`, `kind`, `target_va`, `mem_ref_va`, `is_indirect`) + internal raw fields (`rel_offset`, `va_raw`, `target_va_raw`, `mem_ref_va_raw`).
   - **Manual skip-data loop (Capstone 0.14 `set_detail(true)` + `set_skipdata(false)`):**
     - `set_skipdata(true)` makes `insn_detail()` return `Err(IrrelevantDataInSkipData)` globally in Capstone 0.14.
     - Instead, keep `set_skipdata(false)` and `set_detail(true)`, clamp decode span to `max_insns * arch.max_insn_bytes()` AND prevent `base_va + span` from wrapping `u64::MAX`.
     - Loop `cs.disasm_count(&buf[pos..], va, remaining)`. If decoding stops before `remaining` and `pos < buf.len()`:
       - If `!skip_data`, stop (`truncated` if more bytes remain).
       - If `skip_data`, emit synthetic `kind: "data"`, `mnemonic: ".byte"`, `step = arch.insn_align().min(buf.len() - pos)`, advance `pos += step`, decrement `remaining`, continue.
   - **Exact Multi-Arch Classification (`call`, `jump`, `cond_jump`, `ret`, `cond_ret`, `syscall`, `trap`, `data`, `normal`):**
     - Syscalls (`syscall`, `sysenter`, `int` non-3, `svc`, `ecall`) emit `kind: "syscall"` and do **NOT** terminate CFG blocks! Only hard traps (`ud2`, `hlt`, `int3`, `brk`, `udf`, `ebreak`, `c.ebreak`, `break`) emit `kind: "trap"`.
     - **x86/x86_64/x86_16:** `JMP` vs `Jcc`/`LOOP*`/`J*CXZ`, `CALL`, `RET`/`IRET`, separate direct `target_va` (`!is_indirect`) from `mem_ref_va` (RIP-relative / EIP-relative effective address for `lea`/`mov`/indirect `jmp [rip+disp]` — never poisoning CFG with `.got.plt` slots!).
     - **ARM64:** Check `arm64_detail.cc()` on `ARM64_INS_B` (`AL`/`NV`/`INVALID` -> `jump`, else `cond_jump`); take **LAST** immediate operand for `b`/`bl`/`cbz`/`cbnz`/`tbz`/`tbnz` (so `tbz x0, #5, target` never grabs `#5`!); support PAC (`ret`/`retaa`/`retab`/`eret`, `blr*`, `br*`).
     - **ARM32/Thumb:** Mask `effective_va = base_va & !1` for Thumb; check `arm_detail.cc()` for predicated branches/returns (`bxeq lr`, `popeq {r4, pc}` -> `cond_ret` with fallthrough!); recognize `pop {..., pc}` / `mov pc, lr` (`ret`) and `ldr pc, [...]` / `tbb` / `tbh` (indirect `jump`).
     - **RISC-V 32/64 + RVC:** Classify by `(id, mnemonic, operands)` handling Capstone v5 alias forms (`j`, `jal`, `ret`, `jr`, `jalr`, `c.j`, `c.jal`, `c.jr`, `c.jalr`, `c.beqz`, `c.bnez`, `c.ebreak`) and resolve PC-relative immediate displacements against `insn.address()`.
     - **MIPS 32/64 LE/BE:** `jr $ra` -> `ret`, `jr <other>` -> indirect `jump`, `jalr $zero, rs` -> indirect `jump`, `b` / `beq $zero, $zero` -> unconditional `jump`, pseudo-direct `j`/`jal` target preserves upper 4 bits of `(pc + 4) & !0x0FFF_FFFF` (masked to 32-bit for Mips32*).
3. `plugins/disassembler/src/cfg.rs`:
   - `find_prologues(bytes, slice_offset, arch_override, base_va_override, max_results)`:
     - Caps: `MAX_PROLOGUE_SCAN_BYTES = 1 MiB`, `max_results` in `1..=256` (default `64`), **`MAX_PROLOGUE_VERIFY_ATTEMPTS = 4096`** (prevents O(N) Capstone FFI DoS on repetitive blobs, sets `truncated: true` + `scanned_bytes`).
     - Single Capstone verifier handle with **`set_detail(false)` and `set_skipdata(false)`**.
     - Scans executable `code_regions` when `slice_offset == 0` and container regions exist; otherwise scans raw slice with optional `base_va` annotation.
     - Emits flat primitive records: `{ file_offset, va, region, pattern, preview }` + top-level `{ arch, arch_source, scanned_bytes, hit_count, truncated, warning, prologues }`.
   - `build_basic_blocks(bytes, slice_offset, base_va, arch, syntax, max_blocks)`:
     - Caps: `MAX_CFG_BLOCKS = 64` (default `32`), `MAX_CFG_INSNS_PER_BLOCK = 64`, `MAX_CFG_TOTAL_INSNS = 512`, `MAX_CFG_SLICE_BYTES = 64 KiB` (working slice clamped, never hard-erroring on larger caller slices).
     - `skip_data` is ALWAYS `false` in CFG (`terminator = "invalid"` on undecodable bytes).
     - **MIPS Delay Slots:** When a MIPS `ret`, `jump`, or `cond_jump` is decoded, decode 1 additional 4-byte delay-slot instruction into the SAME block before closing; conditional fallthrough is `delay_slot_end` (`branch + 8`). Guard against EOF (`truncated = true`) and branch-in-delay-slot.
     - **Worklist + Exact-Boundary Splitting:**
       - `BTreeMap<usize, RawBlock>` keyed by `start_rel`; track `decoded_insn_offsets` so back-edges stop immediately without re-decoding.
       - Direct targets ONLY (`!insn.is_indirect`), bounds-checked via `target_va.checked_sub(base_va)` before casting to `usize`.
       - Self-loops (`eb fe`) record target edge before `visited_leaders` skip.
       - Phase 2 splits a block at an interior leader `L` **only if `L` matches an exact instruction start offset** inside that block (recomputing `calls`, `first_insn`, `last_insn`, `terminator = "fallthrough"`, `fallthrough = Some(L)`, and deduplicating against existing `blocks[L]`). If `L` lands mid-instruction, mark the block `overlapping: true` and emit a CFG warning.
     - **Pure-TOON Tabular Output:** Emits flat primitive `blocks[]` (`id`, `start_offset`, `end_offset`, `start_va`, `end_va`, `insn_count`, `terminator`, `call_count`, `overlapping`, `first_insn`, `last_insn`) AND flat primitive `edges[]` (`from`, `to`, `kind`, `target_va`, `in_slice`) so `ToonWriter` compresses BOTH arrays into compact Pure-TOON tabular tables!
4. `plugins/disassembler/src/view.rs`:
   - **4-Pane Layout (Zero Narrow-Terminal Starvation):**
     - Pane 0: `address` / `"Address"` (`Fixed(16)`, Header) — displays `> 0x...` for active cursor row!
     - Pane 1: `bytes` / `"Bytes"` (`Proportional(1)`, Header)
     - Pane 2: `mnemonic` / `"Mnemonic"` (`Fixed(8)`, Header)
     - Pane 3: `operands` / `"Operands"` (`Proportional(3)`, Content)
   - `VIEW_COLS = 8` (better PageDown stride on variable-length instructions); `align_to_row_start(offset, _cols) -> offset`.
   - **Keep SDK default `offset_to_local_coords`** (do NOT override! Preserves `src/ui.rs` `local_row * cols + local_col` cursor navigation math). Inside `transform()`, locate active instruction via `partition_point` over decoded `(start_off, end_off)` spans, apply `row_scroll` so the active instruction stays visible, and mark Pane 0 with `> `.
   - **Truthful Disassembly + Non-Lying Banner:** ALWAYS disassemble from `ctx.start_offset` (never silently teleporting `start_offset == 0` to `entry_file_offset`). When `start_offset == 0` and a container header is detected, prepend 1 banner row (`[ELF x86_64] | entry=0x... | HINT | jump :0x<entry_off> or call detect_arch`).
   - **Hard Transform Cap (`MAX_VIEW_INSNS = 256`):** Bounds `dump --view` (which can pass up to 1 MiB) so transform stays fast and bounded, emitting a truncation footer row if more bytes remain.
   - Full-slice 8-byte chunked FxHash cache keyed on `(start_offset, bytes.len(), content_hash)`.
   - Pure-TOON `get_agent_representation()` using `encode_toon_scalar` on every cell (NO top-level `view:` key).
5. `plugins/disassembler/src/lib.rs`:
   - `DisassemblerPlugin` exported via `export_plugin!(DisassemblerPlugin)`.
   - 4 Tools:
     1. `detect_arch` (`slice_policy: "file_head"`, args: `{}`)
     2. `disasm_at` (`slice_policy: "cursor_slice"`, args: `arch?` string [no rigid enum so aliases pass], `count?` integer 1..=256, `base_va?` int|string `minimum: 0`, `syntax?` `"intel"|"att"`, `skip_data?` boolean) -> emits `arch`, `arch_source`, `syntax`, `slice_offset`, `base_va`, `va_source`, `next_offset`, `next_va`, `bytes_consumed`, `insn_count`, `truncated`, `warning`, `instructions[]`.
     3. `find_prologues` (`slice_policy: "file_head"`, args: `arch?` string, `base_va?` int|string `minimum: 0`, `max_results?` integer 1..=256)
     4. `basic_blocks` (`slice_policy: "cursor_slice"`, args: `arch?` string, `base_va?` int|string `minimum: 0`, `max_blocks?` integer 1..=64, `syntax?` `"intel"|"att"`)

---

## 4. Verification Checklist (Steps 4–6)
- Host unit tests for `PluginSlicePolicy::CursorSlice` (MCP `offset=None,len=None`, `offset=None,len=Some`, focus vs ambient, no-file-open, truncated file, CLI policy resolution).
- Plugin unit tests covering EVERY adversarial trap:
  1. `skip_data = true` over mixed valid+invalid bytes preserves `kind`/`target_va` on valid instructions.
  2. RISC-V 64 RVC (`c.addi16sp`, `c.j`, `c.jr ra`, `jal x0`, `jal ra`, `jalr x0, ra, 0`) at `base_va = 0x400000`.
  3. MIPS32 BE/LE delay-slot CFG (`bne` fallthrough `+8`, `jr $ra` + delay slot included, `j`/`jal` at `0x80001000` preserving upper nibble).
  4. ARM32 odd `e_entry` (`0x10401`) -> `Thumb` + bit-0 strip; ARM32 predicated `bxeq lr` (`cond_ret`) and `pop {r4, pc}` (`ret`).
  5. ARM64 `tbz x0, #5, target` (target != 5), `b.ne` vs `b`; x86_64 `jmp [rip + 0x100]` (`is_indirect: true`, `mem_ref_va`, NOT followed by CFG) and `syscall` (non-terminating).
  6. x86_64 overlapping mid-instruction jump (`eb 01 e8 ...`), self-loop (`eb fe`), diamond+back-edge split deduplication, `base_va = u64::MAX - 4`.
  7. Hostile containers: Java `.class` (`CAFEBABE 0000 0034`) NOT Fat Mach-O, Mach-O `cmdsize == 0`, PE `PointerToRawData == 0`, stripped ELF `PT_LOAD` fallback, `e_phoff = u64::MAX`.
  8. Explicit `syntax: "att"` rejected cleanly on non-x86; `arch` aliases (`amd64`, `aarch64`, `rv64`, `i386`) accepted across CLI & MCP.
  9. `find_prologues` verification budget (`MAX_PROLOGUE_VERIFY_ATTEMPTS`) terminates cleanly on adversarial repetitive bytes.
- Integration tests (`tests/plugin_disassembler_integration.rs`): real `.so`, `CursorSlice` exact cursor-byte parity when `cursor_offset != viewport_start_offset`, 4-pane widths at 120/80/70/40/0 cols, Pure-TOON round-trip across all 4 tools + `read_viewport`.
- Release 3-modality live E2E: CLI + MCP stdio + TUI PTY 120x35.
