# Stage 3B Design & Contract Plan: `derived://` Transform & Carving Workbench

> **Status:** LOCKED (Amended after 3-Auditor Parallel Adversarial Plan Review — Step 3 Complete)
> **Scope:** Wire `src/slot_derived.rs` (`derived://s{id}/{slug}`) end-to-end across Core Engine, Pure-TOON v4.4 MCP, CLI, and TUI with composable transforms, zip-bomb/OOM/SIGBUS safety, and immediate cross-modality interoperability.

---

## 1. Mission & RE Workflows

Reverse engineering routinely requires carving an embedded payload from a multi-gigabyte binary, decoding or decrypting it (repeating-key XOR, byte rotation, bit rotation, Base64, ASCII hex), decompressing it (`zlib`/`gzip`/`deflate`), and immediately inspecting the resulting artifact with Hex, PlainText, `plugin.file_inspector`, `plugin.disassembler`, `plugin.struct_lens`, `search`, `compare_slots`, and `pin_region` — **without polluting disk with temporary files**.

Stage 3B turns `hexing-unit`'s existing `derived://` slot substrate into a first-class **Transform & Carving Workbench** across all 3 modalities:
- **Zero-disk RAM-bounded `derived://` slots:** Produced directly in memory, tracked by `SlotManager`'s global RAM budget & LRU ambient eviction, with full sanitized `SlotOrigin` provenance (`source_slot`, half-open `[start, end)` `source_range`, canonical ASCII `producer`).
- **Composable pipelines (1..=8 steps):** Chain e.g. `base64 | gzip | xor:deadbeef` in a single operation without spawning throwaway intermediate slots, AND chain derived slot -> derived slot iteratively.
- **Immediate 3-modality interoperability:** Every derived slot works transparently with Hex/PlainText/C-ABI plugins, masked-hex `search` (single-slot & `all_slots`), `read_bytes`, `read_context`, `search_history`, `compare_slots`, `pin_region`, `slot_info`, `list_slots`, and `close_slot`.

---

## 2. Crate Dependencies (Pure Rust, Offline-Ready)

Add two minimal, pure-Rust crates (already verified in local Cargo cache / `Cargo.lock`, zero C toolchain dependency):
- `flate2 = { version = "1.1", default-features = false, features = ["rust_backend"] }` (pure-Rust `miniz_oxide` backend for RFC 1950 `zlib`, RFC 1952 `gzip`, RFC 1951 raw `deflate`)
- `base64 = "0.22"` (RFC 4648 standard + URL-safe decoding)

---

## 3. Architecture & Module Seams (Single Source of Truth)

To keep all existing modules safely under AST governance eSLOC budgets (`<= 1000` eSLOC, `ui.rs <= 2500` eSLOC) and satisfy `RULE_4_LEAKY_ABSTRACTIONS` & `RULE_5_WEAK_TYPING`:

| Module | Responsibility | Governance Rules |
| --- | --- | --- |
| `src/transform.rs` | Single Source of Truth: `TransformStep`, `TransformPipeline`, quote-aware DSL parser (`parse_step_spec`, `parse_pipeline_dsl`), bounded/zip-bomb-safe execution, named `const` bounds, canonical ASCII `producer` & auto-label formatting, `FileEngine::derive_slot` | Core headless (`is_core_headless` in `tests/ast_governance.rs`); zero UI/MCP/CLI deps |
| `src/mcp_transform.rs` | MCP `derive_slot` schema (`derive_slot_tool_schema`), strict arg validation (`parse_derive_slot_args`), `DeriveSlotDto` (Pure-TOON v4.4), `pub(crate) fn tool_derive_slot` on `impl McpServer` | `pub(crate) fn` on `impl McpServer` (`RULE_5_WEAK_TYPING`) |
| `src/cli_transform.rs` | CLI `DeriveArgs` + `run_derive_command` (`human`/`toon`/`json`/`--raw`/atomic `--out`) | Standard `CliError` (`0` ok, `2` all errors) |
| `src/ui_transform.rs` | TUI `gt` Derive/Carve modal range+pipeline parser (`parse_tui_derive_input`), modal key handler, sanitized calm overlay renderer (`74%` width, `8` lines height) | Sanitized input/errors, `is_text_input()` enabled |

Minimal wiring touches only:
- `src/lib.rs`: declare `pub mod transform`, `cli_transform`, `mcp_transform`, `ui_transform`.
- `src/slot_derived.rs`: add `preflight_derived_slot_budget`, reject dot-only labels (`"."`/`".."`) -> `"stream"`, sanitize `origin.producer` via `sanitize_single_line_text`.
- `src/backing.rs`: set `self.stale = true` when `HeapSnapshot` `std::fs::metadata` fails (e.g. deleted file), matching `Mmap`/`PagedPread`.
- `src/transformer.rs` & `src/engine.rs`: emit valid empty TOON header on 0-byte viewports (when `cols > 0`) and guard `transform_active_view` against redundant redraw transforms on 0-byte slots.
- `src/picker.rs` & `src/ui.rs`: show `[DERIVED]` badge in footer & slot switcher, show sanitized `origin.producer` and `Source Range: 0x{:x}..0x{:x}` in `gs` preview.
- `src/mcp.rs` + `src/mcp_schemas.rs`: register `"derive_slot"` in `core_host_tool_schemas()`, `core_tool_allowed_keys()`, and `handle_tool_call_with_context`.
- `src/capabilities.rs`: update `CORE_CAPABILITIES`, `render_cli_human_footer()`, and `render_mcp_instructions()`.
- `src/main.rs` + `src/cli.rs`: add `Command::Derive(DeriveArgs)` dispatch.
- `src/config.rs`: add `AppAction::OpenDeriveModal`, bind `gt`, register `"OpenDeriveModal"` in `parse_action` and `"Derive / Carve Slot"` in `description()` (keeping `src/config.rs <= 1000` eSLOC — extract a small helper module if needed).
- `src/ui_overlays.rs`: add `ActiveModal::Derive { input: String, error: Option<String> }` (included in `is_text_input()`), add `AppAction::OpenDeriveModal` to `HELP_GROUPS`.

---

## 4. Core Transform Engine Contract (`src/transform.rs`)

### 4.1 Supported Operations (`TransformStep`)

1. **`Slice`**: Identity carve of `[offset, offset + length)` (half-open) into a `derived://` slot (zero copy).
2. **`Xor { key: Vec<u8> }`**: Repeating-key bytewise XOR (`1..=MAX_XOR_KEY_BYTES` = 4096 bytes), mutated **in-place** on owned `Vec<u8>`.
   - **Zero ambiguity:** Explicit `key_hex` vs `key_utf8` (strictly mutually exclusive).
   - **`key_hex` parsing:** Strip ASCII whitespace first, then strip **at most one** leading `0x`/`0X`, validate non-empty, even length, all `is_ascii_hexdigit()`, `byte_len <= MAX_XOR_KEY_BYTES`.
3. **`Rot { shift: i16, ascii_only: bool }`**: Mutated **in-place**:
   - `rot_mode: "byte"` (default, `ascii_only: false`): `b.wrapping_add(shift.rem_euclid(256) as u8)`.
   - `rot_mode: "ascii"` (`ascii_only: true`): alphabetic Caesar rotation (`A-Z`, `a-z` modulo 26; non-ASCII-alphabetic bytes untouched).
   - `shift` is strictly required (`i16`: `-32768..=32767`).
4. **`Rol { bits: u8 }`** / **`Ror { bits: u8 }`**: Per-byte bitwise rotate left/right (`bits` strictly `1..=7`), mutated **in-place**.
5. **`Zlib`**: RFC 1950 zlib decompression (`flate2::bufread::ZlibDecoder` over `&mut cursor`). Rejects empty input explicitly; tolerates trailing bytes after valid EOS (ideal for carving embedded payloads).
6. **`Gzip`**: RFC 1952 gzip decompression via manual member loop over `flate2::bufread::GzDecoder::new(&mut cursor)`:
   - Rejects empty input explicitly.
   - Enforces `MAX_GZIP_MEMBERS = 1024` (prevents empty-member CPU/allocator DoS bomb).
   - Loops while remaining cursor starts with gzip magic `[0x1F, 0x8B]` (cleanly handles concatenated gzip members AND tolerates non-gzip trailing data after the final valid member).
7. **`Deflate`**: RFC 1951 raw deflate decompression (`flate2::bufread::DeflateDecoder` over `&mut cursor`). Rejects empty input explicitly; tolerates trailing bytes after valid EOS.
8. **`Base64 { url_safe: bool, ignore_whitespace: bool }`**:
   - Default: `url_safe: false`, `ignore_whitespace: true` (in-place `current.retain(|b| !b.is_ascii_whitespace())` to avoid extra 64 MiB copy).
   - Uses `DecodePaddingMode::Indifferent` (accepts padded & unpadded real-world payloads while rejecting invalid alphabet and `len % 4 == 1`).
   - Uses fallible `try_reserve_exact` for output buffer.
9. **`HexDecode`**: Strips ASCII whitespace and `:`/`,` separators, rejects non-hex characters or odd nibble counts, decodes into fallibly allocated `Vec<u8>`.

### 4.2 Bounds, Zip-Bomb Immunity, OOM Safety & SIGBUS Invariants

Named `const`s in `src/transform.rs` (zero raw magic literals):
- `MAX_TRANSFORM_STEPS: usize = 8`
- `MAX_XOR_KEY_BYTES: usize = 4096`
- `MAX_GZIP_MEMBERS: usize = 1024`
- `DEFAULT_DERIVED_MAX_INPUT_BYTES: usize = 16 * 1024 * 1024` (16 MiB — cap when `length` is omitted)
- `HARD_MAX_DERIVED_INPUT_BYTES: usize = 64 * 1024 * 1024` (64 MiB — cap when `length` is explicit)
- `DEFAULT_DERIVED_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024` (16 MiB)
- `HARD_MAX_DERIVED_OUTPUT_BYTES: usize = 64 * 1024 * 1024` (64 MiB)
- `TRANSFORM_DECOMPRESS_CHUNK_BYTES: usize = 16 * 1024` (16 KiB)
- `DERIVED_PREVIEW_BYTES: usize = 32`
- `PRODUCER_XOR_PREVIEW_BYTES: usize = 8`

Hard safety guarantees:
1. **Strict input bounds & no silent truncation:**
   - Pre-read `slot.check_freshness()` before validating `offset`/`length` against `file_size`.
   - `offset > file_size` -> `ExecutionFailed`.
   - Explicit `length == 0` or `length > HARD_MAX_DERIVED_INPUT_BYTES` -> `InvalidArgs` (MCP) / exit 2 (CLI).
   - Explicit `length >= 1` when `offset == file_size` -> `ExecutionFailed("offset is at EOF")`.
   - Omitted `length`: `remaining = file_size - offset`; if `remaining > DEFAULT_DERIVED_MAX_INPUT_BYTES` (16 MiB) -> `ExecutionFailed` asking for explicit `length` (never silently truncates!).
   - Explicit `length` with `offset < file_size` clamps cleanly to `file_size - offset` and records actual `read.bytes.len()` in `origin.source_range` (`[offset, offset + actual_len)`).
2. **Pre-flight RAM budget & slot-cap check (`SlotManager::preflight_derived_slot_budget`):**
   - Validates `label` (`<= 128B`), `producer` (`<= 128B`), and slot-count headroom (free slot or evictable ambient slot) **before** reading or transforming a single byte!
   - Refreshes `auto_budget` **once** before allocating transient buffers (avoiding self-interference TOCTOU) and computes `budget_cap = memory_budget.saturating_sub(protected_ram)`.
   - `effective_max_output = requested_max_output.min(HARD_MAX_DERIVED_OUTPUT_BYTES).min(budget_cap)`.
   - Tracks `capped_by_ram_budget = budget_cap < requested_max_output.min(HARD_MAX_DERIVED_OUTPUT_BYTES)` so exceeding the cap reports `"Memory budget exceeded"` instead of a misleading `max_output_bytes` error.
3. **Per-step `effective_max_output` enforcement & bounded peak RAM:**
   - Rejects `requested_max_output == 0` upfront (`InvalidArgs` / exit 2).
   - Pre-checks 1:1 / non-shrinking first steps (`Slice`/`Xor`/`Rot`/`Rol`/`Ror`) against `effective_max_output` before reading input (still allowing shrinking first steps like `Base64`/`HexDecode` whose input exceeds `effective_max_output` if decoded output fits!).
   - Checks `next.len() <= effective_max_output` on **every** pipeline step.
   - `decompress_bounded`: loops `decoder.read(&mut chunk_buf)` (retrying `ErrorKind::Interrupted`) until `Ok(0)` — never stops early at `max_output_bytes` (so trailing CRC32/Adler32 corruption is always caught!), uses `out.try_reserve(n)`, and aborts immediately when `out.len().saturating_add(n) > effective_max_output`.
   - Calls `output.shrink_to_fit()` before `Arc::new(output)` so RSS matches `FileBacking::ram_bytes()` exactly (no 2x `Vec` over-capacity drift).
4. **SIGBUS & stale-source semantics:**
   - Source bytes read via `read_slot_slice` (freshness check + `find_fresh_pinned_slice` + `read_at_guarded`).
   - `HeapSnapshot` slots mark `stale_source: true` on disk mutation or deletion while continuing to serve their open-time immutable snapshot bytes; `Mmap`/`PagedPread` slots serve fresh disk bytes with `stale_source: true` (both paths explicitly tested!).

### 4.3 Canonical Pipeline DSL & Sanitized `producer`

**Step spec (`parse_step_spec(raw: &str)`):**
- `slice`
- `xor:<hex>` | `xor-hex:<hex>`
- `xor-utf8:<text>` (preserves raw payload verbatim; supports `"..."` quoted escapes `\"`, `\\`, `\n`, `\t`, `\xHH` in TUI DSL; rejects empty key)
- `rot:<shift>` | `rot-ascii:<shift>`
- `rol:<1..=7>` | `ror:<1..=7>`
- `zlib` | `gzip` | `deflate`
- `base64` | `base64-url` | `base64-strict` | `base64-url-strict`
- `hex` | `hex_decode`

**TUI `gt` quote-aware lexer (`parse_tui_derive_input`):**
- Optional leading range token before steps (all half-open `[start, end)`):
  - `+LEN` -> `[cursor, cursor + LEN)`
  - `OFFSET+LEN` -> `[OFFSET, OFFSET + LEN)`
  - `OFFSET..END` -> `[OFFSET, END)` (rejects `END <= OFFSET`)
  - `OFFSET..` -> `[OFFSET, EOF)` (subject to 16 MiB omitted-length cap)
  - Omitted range -> `[cursor, EOF)` (subject to 16 MiB omitted-length cap)
- Optional trailing `@<label>` recognized **only** when preceded by whitespace outside quotes (`\s@[^\s|]+$` at end of string), so unquoted `xor-utf8:admin@corp` stays intact.
- Range-only input (e.g. `+256`, `0x40..0x60 @hdr`) defaults to `[TransformStep::Slice]`. Completely empty input returns a clear usage hint.
- Rejects `offset.checked_add(len).is_none()`, `end <= start`, empty `|` segments, and emits a targeted hint for spaced range syntax like `0x40 + 0x20`.

**Sanitized `producer` & Auto-Label:**
- `Xor` is ALWAYS formatted in `producer` as lowercase hex: `xor(hex:<up_to_8B_hex>)` or `xor(hex:<8B_hex>..[<N>B])` — 100% ASCII-safe, zero escape/Bidi/TOON injection, no raw UTF-8 secret leakage.
- Pipeline `producer` joins steps with `|`, sanitizes via `sanitize_single_line_text`, and truncates on a UTF-8 char boundary with `"..."` to `<= MAX_DERIVED_SLOT_PRODUCER_BYTES` (128).
- Auto `label`: `format!("{}_0x{:x}", first_step_short_name, offset)` truncated to `<= 128` bytes; `sanitize_derived_label` replaces dot-only slugs (`"."`/`".."`) with `"stream"`.

---

## 5. 3-Modality Contracts

### 5.1 MCP Tool: `derive_slot` (`src/mcp_transform.rs`)

- **Strict schema (`additionalProperties: false` at BOTH top level and every `steps[i]` object):**
  - `slot_id`: `slot_id_schema_prop()` (`string | integer`, optional, defaults to Focus Slot)
  - `offset`: optional `integer | string` (default `0`; mutually exclusive with `from_cursor: true`)
  - `from_cursor`: optional `boolean` (default `false`; uses target slot's live cursor offset)
  - `length`: optional `integer | string` (`>= 1`, `<= 64 MiB`; omitted defaults to remaining up to 16 MiB)
  - `op`: optional enum (`slice|xor|rot|rol|ror|zlib|gzip|deflate|base64|hex_decode`), mutually exclusive with `steps`
  - Single-op params (only valid with matching `op`, rejected with `-32602` if paired with `steps`, omitted `op`, or wrong `op`):
    - `key_hex`, `key_utf8` (`xor`, mutually exclusive)
    - `shift` (required `i16` for `rot`), `rot_mode` (`"byte"|"ascii"`, default `"byte"`)
    - `bits` (required `1..=7` for `rol`|`ror`)
    - `url_safe` (bool, default `false`), `ignore_whitespace` (bool, default `true`) (`base64`)
  - `steps`: optional array (1..=8) of strict step objects; omitted `op` + omitted `steps` defaults to `[Slice]`
  - `label`: optional `string` (`<= 128` bytes)
  - `focus`: optional `boolean` (default `true`)
  - `max_output_bytes`: optional `integer | string` (`1..=64 MiB`, default `16 MiB`)
  - `include_viewport`: optional `boolean` (default `false`)
  - `cols`, `rows`: optional viewport dimensions (matching `navigate_offset`)
- **Error-code partition:**
  - `McpError::InvalidArgs` (`-32602`): all static schema/type/range/mutual-exclusion/label-length/op-param validation errors.
  - `McpError::ExecutionFailed` (`isError: true`): no open slot, unknown `slot_id`, `offset > file_size` / EOF, omitted `length` exceeding 16 MiB, corrupt stream/base64/hex, output cap / RAM budget / slot cap exceeded, I/O or SIGBUS failure.
- **View sync:** Calls `self.sync_active_mcp_view()` whenever `opened.focused` is true (emits `notifications/tools/list_changed` if transitioning off a plugin view).
- **Pure-TOON v4.4 Response (`DeriveSlotDto`):**
  - `status: ok`
  - `slot_id`, `uri`, `focused`, `is_derived: true`, `backing` (`"snapshot"` via `BackingKind::as_str()`)
  - `source_slot_id`, `source_start`, `source_end` (exclusive), `input_bytes`, `output_bytes`
  - `producer`, `stale_source`
  - `preview_hex` (pure lowercase hex up to 32 bytes, **no `"..."`**), `preview_ascii` (`printable_ascii_preview`), `preview_truncated` (bool)
  - `evicted_slots` (`w.write_str_array_field("evicted_slots", ...)` -> `evicted_slots[0\t]:`)
  - `total_ram_bytes`, `memory_budget_bytes`
  - Optional indented `viewport:` section when `include_viewport: true`.

### 5.2 CLI Subcommand: `hexing-unit derive` (`src/cli_transform.rs`)

```text
hexing-unit derive <FILE> [OPTIONS]
  -o, --offset <OFFSET>         Start byte offset (default: 0)
  -l, --length <LENGTH>         Input bytes to carve (1..=64MiB; omitted uses EOF if <= 16MiB)
  -s, --step <SPEC>             Transform step in pipeline order (repeatable, no delimiter splitting; default: slice)
      --max-output <SIZE>       Maximum transformed output size (1..=64MiB, default: 16MiB)
      --out <PATH>              Write raw transformed bytes atomically to file
      --force                   Allow atomic overwrite of existing --out file (requires --out)
      --raw                     Write raw transformed bytes directly to stdout (conflicts with --out, --format)
  -f, --format <FORMAT>         Metadata output format: human | toon | json (default: human)
```
- **Exit codes (100% consistent with `src/cli.rs`):** `0` = success, `2` = ALL errors (usage, parse, transform, cap, I/O). Never returns `1`.
- **Safe atomic `--out` write:** Reads + drops `FileBacking` + completes full transform in memory BEFORE touching `--out`; checks `symlink_metadata` (rejects symlinks even with `--force`, directories, FIFOs/devices/sockets); writes sibling temp file (`create_new(true)` + `write_all` + `flush`), then `hard_link` + `remove_file` (without `--force`) or `rename` (with `--force`, safe even when `--out == <FILE>`), removing temp file on any error.
- **Helpful UX:** If a non-`xor-utf8:` `--step` contains `|`, emits hint to use repeated `--step` flags.

### 5.3 TUI Workbench: `gt` Modal (`src/ui_transform.rs`)

- `AppAction::OpenDeriveModal` bound to `gt` in Normal mode (registered in `enum AppAction`, `populate_normal_action_keys`, `parse_action("OpenDeriveModal")`, `description() -> "Derive / Carve Slot"`, `HELP_GROUPS`, and calm `which-key`).
- `ActiveModal::Derive { input: String, error: Option<String> }` included in `ActiveModal::is_text_input()`.
- Filters control / Bidi / zero-width chars in `TypeChar(c)`, caps input length at 512 bytes, and sanitizes rendered input & error strings via `sanitize_single_line_text`.
- Dedicated calm modal geometry (`DERIVE_MODAL_WIDTH_PCT = 74`, `DERIVE_MODAL_HEIGHT_LINES = 8`) with horizontal input scroll, header showing focus slot + cursor offset, concise syntax & examples, and inline error preservation on failure.
- On `<Enter>` success: closes modal, focuses new `derived://s{id}/{slug}` slot, calls `sync_active_slot_layer()`, updates `[DERIVED]` footer badge & `gs` slot switcher (`Source Range: 0x.....0x...`).

---

## 6. Verification & Testing Strategy

1. **Comprehensive Unit & Regression Suite (`tests/stage3b_derived_workbench_tests.rs`):**
   - Every op (`slice`, `xor` hex/utf8, `rot` byte/ascii +/-, `rol`/`ror`, `zlib`, `gzip` single & multi-member, `deflate`, `base64` std/url/strict/unpadded, `hex_decode`) + multi-step pipeline + chained derived->derived.
   - Adversarial security tests: zip bombs (`gzip`/`zlib`/`deflate`), empty-input decompression rejection, `MAX_GZIP_MEMBERS` empty-member DoS bomb, corrupt/truncated streams, `max_output_bytes` enforced on non-decompress steps + `max_output_bytes == 0` rejection, `MAX_TRANSFORM_STEPS + 1`, `MAX_XOR_KEY_BYTES + 1`, `key_hex` double-`0x`/odd/non-hex, strict MCP `additionalProperties: false` (top-level & per-step) + error-code partition (`-32602` vs `isError: true`), omitted-length > 16 MiB silent-truncation prevention, RAM budget cap & `capped_by_ram_budget` message, `max_open_slots` pre-flight, stale-source on BOTH `PagedPread`/`Mmap` (fresh bytes) AND `HeapSnapshot` (frozen bytes + deleted file), zero-byte derived slot across Hex/PlainText/search/plugins/`include_viewport: true`, dot-only label (`".."`) sanitization, Bidi/control chars in `xor-utf8` producer & TUI modal, CLI `--out` symlink/overwrite/self-clobber safety & exit codes `0`/`2`.
   - Full interoperability matrix on `derived://`: `search` (masked hex + `context_bytes`), `read_context`, `search_history`, `compare_slots`, `pin_region`, `set_view_mode`, C-ABI plugin `.so` (`file_inspector`/`disassembler`/`struct_lens`), `slot_info` (`origin`), `list_slots`, `close_slot`.
   - TOON v4.4 Oracle: `toon_format::decode_default` on MCP `derive_slot` (with & without `include_viewport`), CLI `derive --format toon`, and `--agent-help`.
   - TUI `gt` modal: quote-aware `xor-utf8:"a|b@c"`, range-only `+32`, `0x10..0x30 @hdr`, inline error preservation, focus switch + `gs` provenance display.
2. **Hard Gates:** `ast_governance` (0 violations), `clippy --workspace --all-targets -- -D warnings` (0 warnings), `cargo test --workspace` (100% pass), live 3-modality release E2E (CLI + MCP stdio + TUI PTY).
