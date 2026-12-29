# Hexing Unit — Reverse Engineering Master Runbook & Anti-Decay Anchor

> **RE-READ THIS FILE AT EVERY STAGE BOUNDARY** (enforced by `checkpoint_gate.sh`).
> Every stage MUST follow the 6-Step Staff Engineering Gate below before advancing.

---

## 1. North Star Mission
Build the **best human + agentic reverse engineering tool out there**, anchored on three unfair advantages:
1. **Instant 10 GiB-scale, SIGBUS-safe multi-slot core** (`<1 ms` open, `<10 MB` RSS, Focus Depth + Ambient Width, zero-allocation steady-state hot paths).
2. **True 3-modality symmetry (TUI + CLI + Pure-TOON v4.4 MCP)** — humans and AI agents operate on the exact same slots, pins, views, derived slices, and C-ABI plugins with zero drift.
3. **Composable zero-disk `derived://` slots & 3-modality C-ABI plugins** — triage, disassemble, overlay live struct templates, carve/decrypt/decompress in RAM, and search/diff seamlessly.

---

## 2. Non-Negotiable Engineering & Architectural Invariants
- **No workarounds, no lazy patches, no one-off hacks.** Solve root causes at the proper architectural boundary.
- **Single Source of Truth:** Capabilities, schemas, keybindings, constants, config defaults, and TOON field order live in one place and drive TUI, CLI, and MCP together.
- **Clean Decoupling & Lego Seams:** Keep engine headless (zero TUI/MCP coupling inside core engine), plugins isolated behind panic-safe `HEXING_ABI_VERSION` C-ABI vtables, and UI overlays/widgets pure where possible.
- **Safety & Security First:**
  - Zero `.unwrap()` / `.expect()` in production `src/`.
  - Bounded memory / OOM caps on all MCP, CLI, plugin, and derived-slot allocations.
  - SIGBUS immunity on `mmap` reads (freshness + guarded reads + `pread` downgrade).
  - Strict workspace confinement (including `.git` denial).
  - Terminal safety: sanitize Bidi (`U+202E`), control chars, and wide/zero-width glyphs.
- **Hard Automated Gates (Every Stage):**
  - `cargo test --test ast_governance` -> **0 violations** (module eSLOC, fn <= 60 eSLOC / <= 35 stmts / <= 4 nesting, no raw magic literals).
  - `cargo clippy --all-targets -- -D warnings` -> **0 warnings**.
  - `cargo test --no-fail-fast` -> **100% pass**.
- **Operational Rules:**
  - **NEVER stage or commit `reviewers.toml`** (keep it permanently untracked).
  - Always use `Model: "inherit"` when invoking subagents.
  - Keep milestone `git commit`s clean, atomic, and scoped per stage.

---

## 3. Mandatory 6-Step Staff Engineering Gate (Per Feature / Stage)
1. **Context Refresh Hook:** Run `checkpoint_gate.sh --refresh` to re-load this anchor & inspect exact target stage requirements.
2. **Design & Contract Plan:** Write a concrete, Staff-level plan for the feature (architecture, seams, data structures, C-ABI/MCP/CLI/TUI contracts, edge cases, SIGBUS/OOM/security bounds, AST eSLOC budget) in a stage plan section or doc BEFORE coding.
3. **Adversarial Plan Review:** Spawn parallel read-only adversarial reviewers (`Model: "inherit"`: Architecture/Contracts, Correctness/Security/SIGBUS, Perf/Parity/RE-Ergonomics) to attack the plan before implementation; tighten every weakness up front.
4. **Clean Implementation + Targeted Regression & Unit Tests.**
5. **Adversarial Code Audit + Remediation:** Spawn parallel adversarial reviewers against the real implementation; fix all blocking/important findings cleanly.
6. **Live E2E Verification + Gate + Milestone Commit:** Run `checkpoint_gate.sh --verify` + live binary E2E tests (TUI PTY / CLI / MCP / `.so` plugin as applicable), update this runbook's status & commit SHA, and create a clean milestone commit (verifying `reviewers.toml` is excluded).

---

## 4. Stage-by-Stage Execution Roadmap

### [x] Stage 1: Track 4 Full Live E2E Verification, Remediation & Sign-Off
- **Goal:** Prove the compiled `--release` Track 4 binary end-to-end across all 3 modalities, fix any real bugs discovered, update `docs/e2e_test_findings_and_fluency_log.md`, and land the Track 4 milestone commit.
- **Checks:**
  - Live PTY TUI E2E (`70x20`, `80x24`, `130x32` with VT100 capture): Welcome hints, `Ctrl+p` showing `.bin` files, real measured idle CPU `~0%` (was `17.0%`), 1 GiB sparse RSS, `?` scrollable Help, calm multi-row `which-key` + `Esc` cancel, `:` Goto, `g/` match-index sync, `m`/`gm` pins, `gd`/`]d`/`[d` diffs, `gS` cross-slot search, `v` view switch, wide emoji/CJK/Bidi safety.
  - Live CLI E2E: `dump` (`toon`/`hex`/`raw`/`text`), `search` (`text`/`hex`/`--literal`/`-i`/`--all-slots`), `diff`, `config init` -> edit override -> `config show`, `--agent-help`, exit codes `0/1/2`.
  - Fresh Blind Agent MCP Fluency Audit (`self` subagent, `Model: "inherit"`, zero source access) against live `--mcp` binary verifying all 10 pre-Track-4 findings are resolved.
- **Commit SHA:** `519528f`

### [x] Stage 2A: `crates/hexing-plugin-sdk` + Plugin #1 (`plugin.file_inspector`)
- **Goal:** Establish clean Cargo workspace plugin SDK (`HEXING_ABI_VERSION`, panic-safe FFI wrappers, persistent zero-UB scratch buffers) and ship the "front door" RE triage plugin.
- **Capabilities:**
  - Magic/MIME detection + `goblin` container parsing (ELF32/64, PE32/32+, Mach-O 32/64 + Universal Fat, bounded Unix `ar` archives) + pure-Rust signatures (ZIP, PNG, PDF, WASM, Gzip, SQLite, Tar).
  - VA <-> file-offset mapping, sections/segments, entry point, imports/exports/symbols, phased parsing with truncated-prefix fallback and OOM/DoS header caps.
  - Single-pass sliding-window Shannon entropy profile + XOR-masked bitmask-filtered crypto-constant detection (AES S-box, SHA-256/SHA-1/MD5 IVs, CRC32 anchored at +4, ChaCha20).
  - Multi-encoding strings summary (ASCII, UTF-16LE, UTF-16BE) with offsets, VA/section tags, O(K log K) shadow suppression, and adjacent ASCII/UTF-16 preservation.
  - Full 3-modality E2E: compiled release `.so` verified live via `--plugin-dir` in TUI PTY (`v` -> 3 non-collapsed panes + row scroll), CLI (`plugins`, `plugin`, `dump --view`), and MCP (`tools/list`, `FileHead` tools, `set_view_mode`, `read_viewport`).
- **Commit SHA:** `5bfb366`

### [x] Stage 2B: Plugin #2 (`plugin.disassembler`)
- **Goal:** Multi-arch demand-driven sliding-window disassembler (x86/x64, ARM32, ARM64/AArch64, RISC-V, MIPS via Capstone).
- **Capabilities:**
  - Auto-detect arch from container headers (ELF/PE/Mach-O) or explicit arch override for raw firmware/shellcode.
  - 4-pane TUI & Pure-TOON MCP viewport: `Address | Bytes | Mnemonic | Operands/Target` with resolved relative branch/call targets.
  - Callable 3-modality tools: `disasm_at(offset, arch, count)`, `find_prologues`, `basic_blocks` (local CFG summary).
  - Full 3-modality E2E on real compiled ELF/x86_64 + synthetic ARM64/RISC-V byte blobs.
- **Commit SHA:** `ec4d507`

### [x] Stage 2C: Plugin #3 (`plugin.struct_lens`)
- **Goal:** Live declarative binary struct / template engine ("Agent-Iterative 010 Editor / ImHex").
- **Capabilities:**
  - Declarative schema (JSON/TOML): `u8..u64`/`i8..i64` LE/BE, `f32`/`f64`, fixed & length-prefixed arrays, `cstr`/UTF-16 strings, bitflags, enums, nested structs, relative offset jumps.
  - Multi-pane TUI & Pure-TOON MCP view: `Field | Offset | Type | Raw | Value`, plus MCP/CLI `apply_schema` / `list_templates` tools for iterative agent schema refinement.
  - Embedded starter templates: SQLite 100-byte header + B-tree page header, PNG chunk, ZIP local file header, ELF64 header, PE DOS/COFF header.
  - Full 3-modality E2E proving agent iterative schema hypothesis & refinement loop.
- **Commit SHA:** `34e3934`

### [x] Stage 3A: Masked Hex Wildcard Search + Match Context Chunking
- **Goal:** Upgrade core SIMD streaming search & agent context ergonomics.
- **Capabilities:**
  - Wildcard/masked hex byte patterns (`48 8B ?? 4? C3`, `0x??`, `\x4?`, `?`) in `src/hex_pattern.rs`, `src/search.rs` & `src/search_stream.rs` with SIMD exact-run + SWAR nibble anchors, forward/backward streaming overlap-free guarantees across all 3 backings, and DoS/UTF-8 bounds.
  - Match context chunking: `context_bytes` on `search` (`-C`/`--context` in CLI) + dedicated `read_context` MCP tool & `context` CLI subcommand with stale-pin bypass and SIGBUS-safe reads.
  - Per-slot stateful search history (`search_history` MCP tool, `slot_info` preview, TUI `/` Up/Down deduplicated recall isolated per slot) + strict MCP `additionalProperties: false` schema enforcement and Pure-TOON v4.4 compliance.
- **Commit SHA:** `3e074e6`

### [x] Stage 3B: `derived://` Transform & Carving Workbench
- **Goal:** Wire `src/slot_derived.rs` studs end-to-end into MCP, CLI, and TUI.
- **Capabilities:**
  - Single-source-of-truth headless transform & carving engine (`src/transform.rs`, `src/transform_dsl.rs`) supporting 1..=8 composable steps (`slice`, `xor` hex/utf8, `rot` byte/ascii, `rol`/`ror`, `zlib`, multi-member `gzip` capped at 1024 members, raw `deflate`, chunked `base64` std/url/strict, `hex_decode`) with zip-bomb immunity, bounded `try_reserve_exact` capacity caps, single `auto_budget` refresh, two-phase eviction protecting Focus Slot first, and deleted-file staleness detection across all 3 backings.
  - Full 3-modality symmetry: MCP `derive_slot` (strict `additionalProperties: false`, `from_cursor`, `include_viewport`, Pure-TOON v4.4, `notifications/tools/list_changed` view sync), CLI `hexing-unit derive` (`human`/`toon`/`json`/`--raw`/symlink-safe atomic `--out` with `--force`, exit `0`/`2`), and TUI `gt` calm modal (`+len`, `off+len`, `off..end`, quote-aware `xor-utf8`, `@label`, `[DERIVED]` footer & `gs` provenance preview).
  - Immediate interoperability verified across Hex/PlainText/real C-ABI `.so` plugins, masked-hex `search` (`single_slot` & `all_slots`), `read_context`, `search_history`, `compare_slots`, `pin_region`, `slot_info`, `list_slots`, `close_slot`, and 0-byte derived slots.
- **Commit SHA:** `a83a34e`

### [x] Stage 3C: TUI Live Data Inspector + Inline Diff Highlighting
- **Goal:** High-value human RE ergonomics in TUI with live PTY E2E verification.
- **Capabilities:**
  - Toggleable **Live Data Inspector** bottom dock (`i`, `src/inspector.rs` & `src/ui_inspector.rs`) decoding `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`f32`/`f64` (LE & BE), binary bits, Bidi/control-safe UTF-8 scalar, and live peer diff comparison (`s2:XX!=s1:YY` / same-slot `@0x..`) at the cursor offset with zero-alloc viewport slice fast path, live `fstat` pin/`PagedPread` freshness guards, and graceful narrow/short-terminal degradation (`[Insp:h>=11]`).
  - **Inline Diff Highlighting** in Hex & Symbol panes whenever `compare_state` is active on the Focus Slot: `O(log N + K)` `partition_point` projection into pre-reserved sorted/merged `active_diff_ranges`/`inactive_diff_ranges` intervals in `src/transformer.rs` with zero steady-state heap allocations (verified by `zero_allocation_steady_state`), `Cursor > ActiveSearchMatch > InactiveSearchMatch > ActiveDiff > InactiveDiff > Base` precedence, contrast-hardened Vim `DiffChange`/`DiffDelete`/`DiffText` theme derivation (`src/theme.rs`), `]d`/`[d` stepping with cross-view alignment, and `Esc`/stale/close invalidation.
  - Final full-suite live release E2E pass across all Stage 2 & Stage 3 capabilities: Controlling-PTY TUI (`120x30`), CLI, and MCP stdio JSON-RPC with all 3 release `.so` plugins.
- **Commit SHA:** *(Stage 3C milestone commit)*

### [x] Stage 4A: C-ABI v3 `FFIByteSource` Random Access & Streaming Across Host and All Plugins
- **Goal:** Eliminate the 1 MiB contiguous-slice bottleneck at the C-ABI plugin boundary by giving dynamic `.so` plugins direct, SIGBUS-safe, budget-enforced positional reads (`FFIByteSource::read_at`) over the host's `BackingReadHandle` (`HeapSnapshot`, `Mmap`, `PagedPread`, and `derived://`), plus CLI/MCP plugin ergonomics polish.
- **Capabilities:**
  - **C-ABI v3 (`HEXING_ABI_VERSION = 3`):** Stack-scoped 32-byte `FFIByteSource` + safe SDK `ByteSource<'a>` (`crates/hexing-plugin-sdk`) bridged via `HostByteSourceCtx` (`src/plugin_source.rs`) with `VIEWPORT` (256 KiB / 2 MiB / 128 calls) and `TOOL` (4 MiB / 32 MiB / 4096 calls) atomic budgets, strict pointer disjointness (`out_ptr`/`out_read`/`ctx`/backing), Mmap truncation SIGBUS safety, portable per-field `addr_of!` vtable validation, stale v2 rejection, and zero steady-state TUI heap allocations (verified by `zero_allocation_steady_state` with live `HostByteSourceCtx`).
  - **All 3 Dynamic `.so` Plugins Upgraded:**
    - `plugin.file_inspector`: Scatter-read ELF32/64 (including extended sh0/shstrndx/phnum), PE32/32+ (cross-section RVA imports/exports), Mach-O thin & Fat (`LC_DYSYMTAB` targeted extdef/undef reads, `image_base`), and `ar` archives; single-pass bounded-RAM streaming `strings_stream.rs` with arbitrary-length streaming `filter`; `win_size`-aligned streaming `entropy.rs` + crypto constant detection; `FileHead` 64 KiB pre-read + full-file `file_size`.
    - `plugin.disassembler`: Scatter-read ELF/PE/Mach-O container arch & full VA mappings from `source[0x0..]` (with raw/`derived://` prologue fallback) and 64 KiB streaming `cfg_stream.rs` prologue scanning with cross-chunk overlap.
    - `plugin.struct_lens`: Out-of-slice pointer jumps (`OffsetBase::FileStart`) via `ByteSource`, strict explicit `--length` sequential bounding + `u64` high-water tracking, `restore_cursor` isolation, stateless `"slice_policy": "none"` on `validate_schema`, compact `list_templates` (`skip_serializing_if` zero `:null`), and DSL quick-ref hints.
  - **CLI/MCP Ergonomics:** `PluginSlicePolicy::None` (0-slot MCP & file-less CLI), `Viewport` offset alignment fix (`viewport_start_offset()`), clean binary search preview sanitization, and `max_matches` batch truncation fix.
  - **Verification:** 2-way adversarial plan review + 2-way adversarial code audit (all findings remediated) + `tests/stage4a_plugin_bytesource_tests.rs` + live `--release` E2E across CLI, MCP stdio, and Controlling-PTY TUI (`120x32` & `80x24`) on a 7.92 MiB Rust ELF64 (34 sections, zero `parse_warning`) and a 1 GiB sparse ELF64 (`PagedPread`: 0.9 ms MCP / 4.7 ms CLI).
- **Commit SHA:** *(Stage 4A milestone commit)*

---

## 5. Checkpoint & Decision Log
- `2026-12-24`: Locked master runbook & anti-decay checkpoint gate; upgraded Plugin #2 from `plugin.sqlite` to `plugin.disassembler` and added Plugin #3 `plugin.struct_lens` (subsuming SQLite and other formats as declarative templates).
- `2026-12-24`: Completed Stage 2A (`crates/hexing-plugin-sdk` + `plugins/file_inspector` + host ABI/schema/slice-policy/narrow-terminal hardening) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit & full remediation, and live 3-modality release `.so` E2E verification.
- `2026-12-25`: Completed Stage 2B (`plugins/disassembler` + host `PluginSlicePolicy::CursorSlice` + CLI/MCP/TUI parity & hardening) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit & full remediation, and live 3-modality release `.so` E2E verification on `/bin/ls`.
- `2026-12-25`: Completed Stage 2C (`plugins/struct_lens` declarative binary struct & template engine: JSON/TOML dual parser, O(V+E) validator, bounded evaluator, 8 starter templates, 5-pane viewport + live raw scalar probe, zero-file MCP tools) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit & full remediation, and live 3-modality release `.so` E2E verification on `/bin/ls`.
- `2026-12-27`: Completed Stage 3A (`src/hex_pattern.rs` + `src/search_context.rs` + masked hex SIMD/SWAR streaming + match context chunking + `read_context` + per-slot `search_history` + TUI `/` Up/Down recall + strict MCP arg validation + Pure-TOON empty-array hardening) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit (all 23 findings remediated + regression-tested), and live 3-modality release E2E verification.
- `2026-12-28`: Completed Stage 3B (`src/transform.rs`, `src/transform_dsl.rs`, `src/mcp_transform.rs`, `src/cli_transform.rs`, `src/ui_transform.rs` + core `slot_derived`/`backing`/`toon`/`transformer`/`picker` hardening) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit (all blockers & important findings remediated + 11 Stage 3B integration/regression tests), and live 3-modality release E2E verification (CLI + MCP stdio with real `.so` plugin + TUI PTY).
- `2026-12-28`: Completed Stage 3C (`src/inspector.rs`, `src/ui_inspector.rs`, `src/theme.rs` + `transformer`/`backing`/`buffered_file`/`slot_derived`/`engine`/`engine_cross_slot`/`ui`/`ui_overlays`/`config` integration & hardening) through all 6 Staff Engineering Gate steps including 3-auditor adversarial plan review, 3-auditor adversarial code audit (0 blockers; all important & minor findings remediated + 13 Stage 3C integration/rendering tests + zero-alloc dense-diff scroll verification), and full release E2E verification across Controlling-PTY TUI, CLI, and MCP stdio with all 3 `.so` plugins.
- `2026-12-28`: Completed Stage 4A (C-ABI v3 `FFIByteSource` / `read_at` across `crates/hexing-plugin-sdk`, `src/plugin_source.rs`, host `plugin`/`plugin_tools`/`mcp`/`mcp_tools`/`cli`/`cli_ops`, and all 3 dynamic `.so` plugins `file_inspector`, `disassembler`, `struct_lens`) through all 6 Staff Engineering Gate steps including 2-way adversarial plan review, 2-way adversarial code audit (all findings remediated), `stage4a_plugin_bytesource_tests`, 0 AST violations, 0 clippy warnings, 0 steady-state TUI allocs, and live `--release` 3-modality E2E on a 7.92 MiB Rust ELF64 and 1 GiB sparse ELF64.
