# Stage 2C Design & Contract Plan: `plugin.struct_lens` (Declarative Binary Struct & Template Engine)

> **Status:** Draft for Parallel Adversarial Plan Review (Staff Engineering Gate Step 2 -> Step 3)
> **Crate:** `plugins/struct_lens` (`cdylib` + `rlib`, plugin ID `plugin.struct_lens`)
> **Host Changes:** **Zero C-ABI changes** (`HEXING_ABI_VERSION` unchanged); workspace `Cargo.toml` adds `plugins/struct_lens` member only.

---

## 1. Mission & Architectural North Star
Deliver an **"Agent-Iterative 010 Editor / ImHex"** binary struct overlay plugin that lets both humans and AI agents:
1. Immediately inspect known binary headers (`SQLite`, `PNG`, `ZIP`, `ELF64`, `PE`) with zero ceremony in the 5-pane TUI & Pure-TOON MCP viewport (`Field | Offset | Type | Raw | Value`).
2. Author, test, validate, and iteratively refine declarative binary schemas (JSON object, JSON string, or TOML string) via `apply_schema`, `list_templates`, and `validate_schema` across CLI and MCP on any focus slot, ambient slot, or future `derived://` slot.
3. Verify reverse-engineering hypotheses using built-in field assertions (`expect`), dynamic length-prefixed arrays/strings (`count_field`), conditional fields (`when`), pointer/offset jumps (`offset: { from_field }`, optional `restore_cursor`), enums, bitflags, and typed RE display formatters (`hex`, `dec`, `bin`, `ipv4`, `ipv6`, `unix_ts`).

---

## 2. Module Layout & AST Governance Budget

Workspace crate: `plugins/struct_lens/` (depends only on `hexing-plugin-sdk`, `serde`, `serde_json`, `toml` — zero native C deps, fast compile, 100% safe Rust `#![forbid(unsafe_code)]` except SDK `export_plugin!`).

| Module | Responsibility | Target eSLOC | Max Fn eSLOC |
| --- | --- | --- | --- |
| `src/schema.rs` | Canonical `StructSchema` AST (JSON + TOML dual parser, nesting pre-check, `IntLit`, `OffsetSpec`) | ~420 | <= 55 |
| `src/validate.rs` | Static schema validation (O(V+E) 3-color DFS cycles/depth, bounded error/field/table budgets, scope & attribute checks) | ~520 | <= 55 |
| `src/eval.rs` | Bounded, panic-free struct evaluator (cursor state, scope map for `count_field`/`when`/`from_field`, assertions, arrays, nested structs, pointer jumps) | ~480 | <= 55 |
| `src/format.rs` | Scalar decoding (`u8..u64`, `i8..i64`, `f32`, `f64`), enum/bitflag/display formatting (`hex`, `dec`, `bin`, `oct`, `ipv4`, `ipv6`, `unix_ts`, `cstr`, `utf16le/be`), terminal-safe sanitization | ~340 | <= 55 |
| `src/templates.rs` | Single-source-of-truth embedded starter templates (`sqlite_header`, `sqlite_btree_page`, `png_ihdr`, `png_chunk`, `zip_local_header`, `elf64_header`, `pe_header`, `tlv_stream`) + magic matcher | ~380 | <= 55 |
| `src/view.rs` | 5-pane TUI/MCP viewport (`Field | Offset | Type | Raw | Value`), auto-template matching + raw scalar probe fallback, content-hash cache, cursor-row highlight, tab-delimited Pure-TOON agent rep | ~320 | <= 55 |
| `src/lib.rs` | `HexingPlugin` impl, `MCP_TOOL_SCHEMA`, strict tool argument validation (`list_templates`, `apply_schema`, `validate_schema`), `export_plugin!` | ~320 | <= 55 |
| `src/tests.rs` | Comprehensive unit & adversarial regression test suite | ~450 | N/A (`#[cfg(test)]`) |
| `tests/plugin_struct_lens_integration.rs` | Host `.so` integration test: real dynamic loading, 5-pane widths (`120/80/70/40/0`), CLI + MCP `apply_schema` iterative refinement loop, Pure-TOON round-trip | ~300 | N/A |

All production files stay far below the 1000 eSLOC limit, every function <= 60 eSLOC / <= 35 stmts / <= 4 nesting, zero raw magic numbers, zero `.unwrap()`/`.expect()`.

---

## 3. Declarative Schema Specification (Single Canonical AST)

### 3.1 Input Formats
A schema may be provided in `apply_schema` or `validate_schema` as:
- A JSON object directly (`"schema": { "name": "...", "fields": [...] }`) — zero escaping friction for MCP agents!
- A JSON string (`"schema": "{\"name\":...}"`) — easy for CLI `--arg` or file piping.
- A TOML string (`"schema": "name = 'pkt'\nendian = 'be'\n[[fields]]\n..."`) — clean for human authors!
- Auto-detection for string inputs: trim whitespace; if starts with `{`, parse as JSON (return JSON error on failure); otherwise parse as TOML (return TOML error on failure).
- Hard input size limit: `MAX_SCHEMA_BYTES = 256 * 1024` (checked BEFORE parsing).

### 3.2 Top-Level `StructSchema`
```json
{
  "name": "my_format",
  "description": "Optional human/agent summary",
  "endian": "le",
  "magic": { "offset": 0, "hex": "89 50 4e 47 0d 0a 1a 0a" },
  "enums": {
    "ColorType": { "0": "Grayscale", "2": "Truecolor", "6": "TruecolorAlpha" }
  },
  "bitflags": {
    "ZipFlags": { "0x0001": "ENCRYPTED", "0x0008": "DATA_DESCRIPTOR", "0x0800": "UTF8" }
  },
  "structs": {
    "Point": [
      { "name": "x", "type": "i32" },
      { "name": "y", "type": "i32" }
    ]
  },
  "fields": [ ... ]
}
```
- `endian` defaults to `"le"` (aliases: `"le"`, `"little"`, `"be"`, `"big"`).
- `enums` keys accept decimal (`"2"`) or hex (`"0x3e"`) integer strings mapped to symbolic labels.
- `bitflags` keys accept positive non-zero `u64` masks (`"0x1"`, `"1"`, `"0x20000000"`).

### 3.3 `FieldSpec` & Supported `FieldType`
Every field specifies `name: String` and `type: String`:
- **Scalars:** `u8`, `i8`, `u16`, `i16`, `u32`, `i32`, `u64`, `i64`, `f32`, `f64`
  - Shorthand endian-suffixed aliases accepted everywhere: `u16le`, `u16be`, `i16le`, `i16be`, `u32le`, `u32be`, `i32le`, `i32be`, `u64le`, `u64be`, `i64le`, `i64be`, `f32le`, `f32be`, `f64le`, `f64be`.
  - Optional per-field `endian`: overrides schema default (error if conflicting with endian-suffixed type alias!).
- **Raw & String Types:**
  - `bytes`: fixed `count` or dynamic `count_field` (required; capped at `MAX_BYTES_FIELD_LEN = 64 KiB`).
  - `ascii` / `utf8`: fixed `count` or dynamic `count_field` (required; capped at `MAX_BYTES_FIELD_LEN`).
  - `cstr`: NUL-terminated string scanning up to `max_len` (default `256`, max `4096`) or slice end; cursor advances past terminating `0x00` (or stops at cap/EOF with status `"unterminated"` if NUL not found within `max_len`).
  - `utf16le` / `utf16be`: fixed `count` (in UTF-16 code units!) or `count_field` (in code units!), OR `null_terminated: true` (scanning up to `max_len` code units, default `256`, max `2048`, advancing past `0x0000`).
  - `padding` / `skip`: fixed `count` or `count_field` bytes; advances cursor without hex-dumping large zero runs.
- **Composite Types:**
  - `struct`: either `struct_ref: "NamedStruct"` (looked up in top-level `structs`) OR inline `fields: [...]` (mutually exclusive — reject both or neither!).
  - `array`: requires `element` (inline `FieldSpec` without needing `name`, or shorthand `element_type: "u32"` / `struct_ref: "Entry"`). Count specified via EXACTLY ONE of:
    - `count: usize` (static count)
    - `count_field: String` (references an earlier integer scalar field in the current struct scope!)
    - `repeat_until_eof: true` (repeats while `cursor < slice.len()`, strictly bounded by `MAX_ARRAY_ELEMENTS = 256` and zero-progress guard so zero-byte elements cannot loop forever!).
- **Positioning (`offset`)**:
  - `offset` is optional; if omitted, field starts at current sequential cursor.
  - Supports:
    - Non-negative integer (`60`) -> relative to current struct start (or slice start at top level).
    - String: `"0x3c"` (absolute from struct/slice start), `"+4"` / `"-2"` (signed delta relative to current cursor!).
    - Object: `{ "from_field": "e_lfanew", "add": 0, "base": "slice_start" | "struct_start" | "here" }` (default `base = "slice_start"`).
  - `restore_cursor: bool` (default `false`): when `true`, saves cursor before jumping to `offset` and restores it after decoding the field (like Kaitai `instances` / ImHex `@ offset`).
- **Conditional Inclusion (`when`)**:
  - `{ "field": "page_type", "op": "eq" | "ne" | "gt" | "ge" | "lt" | "le" | "bit_set" | "bit_clear" | "in", "value": <u64 | i64 | [u64]> }`
  - Evaluates against previously decoded scalar fields in the current struct scope (supports dot-lookup of parent/ancestor scopes if unambiguous? Better: current struct scope first, then parent scopes walking outward — simple, predictable lexical scoping!).
  - When false, field is skipped cleanly (not emitted as an error).
- **Display, Enums, Bitflags & Assertions:**
  - `enum_ref: String` or inline `enum_values: { "0": "NONE", ... }` (integer fields only).
  - `flags_ref: String` or inline `flag_bits: { "0x1": "READ", ... }` (unsigned integer fields only; reports unknown remaining bits as `| 0x...`).
  - `display`: `"auto"` (default), `"dec"`, `"hex"`, `"bin"`, `"oct"`, `"ipv4"` (`u32` or 4-byte `bytes`), `"ipv6"` (16-byte `bytes`), `"unix_ts"` (`u32`/`i32`/`u64`/`i64` formatted as ISO-8601 UTC `YYYY-MM-DDTHH:MM:SSZ` via pure-Rust Howard Hinnant civil-from-days math — zero `chrono` dependency!).
  - `expect`: optional string assertion!
    - For integers: accepts decimal or `0xHEX` (e.g. `"0x00004550"` or `"100"`).
    - For `bytes`: hex byte string (spaces optional, e.g. `"89 50 4e 47 0d 0a 1a 0a"`).
    - For strings (`ascii`/`utf8`/`cstr`/`utf16*`): exact string comparison (with `\0` escape support if needed, or exact UTF-8 match).
    - Records `status: "ok"` vs `"mismatch"` (with `note: "expected ... got ..."`), increments `valid_assertions` or `failed_assertions`, and NEVER aborts decoding subsequent fields!

---

## 4. Security, OOM, Recursion & DoS Bounds
| Invariant | Hard Cap | Failure Behavior |
| --- | --- | --- |
| Schema text size | `MAX_SCHEMA_BYTES = 256 KiB` | Reject before parsing with clear error |
| Schema field/struct definitions | `MAX_SCHEMA_DEFS = 512` total fields, `64` structs/enums/bitflags | Reject during `validate_schema` |
| Nesting / recursion depth | `MAX_EVAL_DEPTH = 16` (plus static cycle detection in `validate_schema`!) | Static cycle rejected at validation time; depth cap enforced at runtime |
| Output rows per evaluation | `MAX_EVAL_ROWS = 512` | Stop emitting rows, set `truncated: true`, emit warning |
| Array elements per array | `MAX_ARRAY_ELEMENTS = 256` | Cap iteration at 256, set `truncated: true`, emit warning |
| Total evaluation steps | `MAX_EVAL_STEPS = 4096` | Stop evaluation, set `truncated: true`, emit warning |
| `bytes`/`ascii`/`utf8` field len | `MAX_BYTES_FIELD_LEN = 64 KiB` | Cap read or return `"capped"` status + warning |
| `cstr` / null-term `utf16` max | `MAX_CSTR_LEN = 4096` bytes (`2048` UTF-16 units) | Stop at cap with status `"unterminated"` |
| Zero-progress `repeat_until_eof` | Must advance cursor `> 0` bytes per iteration | Break immediately with warning `"zero-length array element stopped repeat_until_eof"` |
| Integer/offset math | 100% `checked_add` / `checked_sub` / `usize::try_from` | Out-of-bounds field emits `status: "oob"` / `"truncated"` cleanly; zero panics |
| Terminal & TOON safety | `sanitize_single_line_text` + `encode_toon_scalar` on every field name/value/note | Zero ANSI/CSI/Bidi/newline injection |

---

## 5. 3-Modality Contracts (TUI + CLI + MCP)

### 5.1 5-Pane Viewport (`Field | Offset | Type | Raw | Value`)
```rust
pub static STRUCT_LENS_PANES: &[FFIPaneMetadata] = &[
    FFIPaneMetadata::proportional("field", "Field", 2, true),
    FFIPaneMetadata::fixed("offset", "Offset", 10, true),
    FFIPaneMetadata::fixed("type", "Type", 10, true),
    FFIPaneMetadata::proportional("raw", "Raw", 2, true),
    FFIPaneMetadata::proportional("value", "Value", 3, false),
];
```
- At `120` cols: `Field=26, Offset=10, Type=10, Raw=26, Value=42` (zero starvation).
- At `70` cols: `Field=12, Offset=10, Type=10, Raw=12, Value=20` (zero starvation).
- At `40` cols: `Field=4, Offset=10, Type=10, Raw=4, Value=6` (all 5 panes non-zero).
- At `0` cols: `[0, 0, 0, 0, 0]`.
- `VIEW_COLS = 16`, `align_to_row_start` returns `offset` (byte-exact cursor anchoring, same as `plugin.disassembler`).
- Auto-behavior in `transform(ctx)`:
  1. Checks embedded magic-bearing templates against `ctx.bytes` (at `start_offset == 0`: `sqlite_header`, `png_ihdr`, `zip_local_header`, `elf64_header`, `pe_header`; at any `start_offset > 0`: `zip_local_header`, `png_ihdr`, `sqlite_header`, or known PNG chunk type).
  2. If a template matches -> evaluates it directly on `ctx.bytes` starting at `ctx.start_offset` and renders a 1-line `[template: <id>]` banner + all decoded field rows!
  3. If no template matches -> renders a **Live Raw Scalar Probe** at `ctx.start_offset` (`u8`, `i8`, `u16le`, `u16be`, `u32le`, `u32be`, `u64le`, `u64be`, `f32le`, `f64le`, `ascii[16]`) + `[raw probe — call apply_schema]` banner!
- Active cursor indicator (`> `) via `partition_point` on field `[start_off, end_off)` ranges; returns `None` when `cursor_offset < first.start_off` or `cursor_offset >= last.end_off`.
- `get_agent_representation()` emits **tab-delimited Pure-TOON v4.4**:
  ```toon
  plugin: plugin.struct_lens
  template: sqlite_header
  offset: 0x0
  cursor_offset: 0x0
  bytes_in_window: 100
  truncated: false
  rows[16	]{field	offset	type	raw	value}:
    ...
  ```

### 5.2 Exported MCP / CLI Tools (`MCP_TOOL_SCHEMA`)
1. **`list_templates`** (`slice_policy: "viewport"`)
   - Args: `{ "template_id"?: string }` (`additionalProperties: false`)
   - Returns: `{ slice_offset, slice_len, template_count, matched_templates[], templates: [{ id, name, magic_hex, field_count, matches_slice, description }], schema_json? }`
   - When `template_id` is passed, validates it exists (error if unknown) and includes `schema_json` (the full JSON schema of that template so an agent can immediately inspect, edit, and feed it back into `apply_schema`!).
2. **`apply_schema`** (`slice_policy: "cursor_slice"`)
   - Args:
     - `template`?: `string` (built-in template ID)
     - `schema`?: `["object", "string"]` (inline JSON object, JSON string, or TOML string)
     - Exactly ONE of `template` or `schema` must be provided!
     - `endian`?: `"le" | "be"` (optional top-level endian override)
     - `max_rows`?: `integer` (`1..=512`, default `256`)
     - `additionalProperties: false`
   - Returns flat Pure-TOON-friendly JSON:
     - `schema_name`, `endian`, `slice_offset`, `bytes_available`, `bytes_consumed`, `bytes_remaining`, `next_offset`, `tail_preview_hex`, `tail_preview_ascii`, `field_count`, `valid_assertions`, `failed_assertions`, `parse_errors`, `truncated`, `warning`
     - `fields`: `[{ path, offset, size, field_type, raw_hex, value, status, note }]`
3. **`validate_schema`** (`slice_policy: "viewport"`)
   - Args: `{ "schema": ["object", "string"] }` (`required: ["schema"]`, `additionalProperties: false`)
   - Returns: `{ valid: bool, schema_name, endian, field_count, struct_count, enum_count, bitflag_count, errors: [string] }` (always returns structured diagnostics cleanly so agents can fix schema bugs in one turn!).

---

## 6. Verification & E2E Plan
1. **Unit & Adversarial Tests (`plugins/struct_lens/src/tests.rs`):**
   - Every embedded template validated against `validate_schema` AND tested against realistic binary fixtures (SQLite 100-byte header + interior/leaf B-tree pages, PNG IHDR + chunk, ZIP local header with dynamic filename + bitflags, ELF64 header, PE DOS->COFF jump via `from_field: "e_lfanew"`!).
   - Both JSON object, JSON string, and TOML string schema inputs producing identical output.
   - `when` conditionals (`eq`, `ne`, `gt`, `ge`, `lt`, `le`, `bit_set`, `bit_clear`, `in`).
   - `offset` relative (`+4`, `-2`), absolute (`0x10`), dynamic `from_field` with `restore_cursor: true` and `restore_cursor: false`.
   - `expect` assertion pass/fail counters without aborting remaining fields.
   - `display` formatters (`hex`, `dec`, `bin`, `oct`, `ipv4`, `ipv6`, `unix_ts` including epoch 0, 2026, negative pre-1970, and overflow bounds).
   - Hostile/DoS cases: cyclic `struct_ref` A->B->A rejected at validation, `count_field = 0xFFFFFFFF` capped cleanly at `MAX_ARRAY_ELEMENTS`, `repeat_until_eof` over zero-length element halts immediately, `offset = u64::MAX` returns `oob` without panic, oversized schema `> 256 KiB` rejected, Bidi/CSI injection in binary strings scrubbed.
   - Viewport auto-match + raw scalar probe + out-of-window cursor + tab-delimited Pure-TOON round-trip.
2. **Host Integration Tests (`tests/plugin_struct_lens_integration.rs`):**
   - Load real `libhexing_plugin_struct_lens.so` via `PluginManager`, verify 3 tools, slice policies (`FileHead`, `CursorSlice`, `Viewport`), 5-pane widths across `120/80/70/40/0`, CLI `--arg` and `--args-json`, and full MCP agent iterative schema hypothesis & refinement workflow (1: `list_templates` -> 2: `apply_schema` initial hypothesis with 1 assertion mismatch -> 3: refined schema with `count_field` + `bitflags` + `when` -> 100% pass + Pure-TOON `toon_format::decode_default` round-trip!).
3. **Live 3-Modality Release E2E:**
   - Compiled `--release` binary + `libhexing_plugin_struct_lens.so` across CLI, MCP stdio, and 120x35 TUI PTY (`v` -> `Struct Lens` -> 5 panes visible -> `:0x...` -> `q` exit 0).

---

## 7. Adversarial Plan Review Amendments (Locked Before Implementation)
All findings from the 3 parallel plan reviewers (Architecture/Host Contracts, DSL Correctness/Security, RE Formats/Ergonomics) are incorporated:
1. **`list_templates` uses `slice_policy: "viewport"`** (works cleanly even when no file is open in MCP without `NoFileDataLoaded` or 1 MiB allocation; matches magic automatically on open files at offset 0 or explicit `offset: 0`).
2. **Edition 2024 Safety & AST Governance:** `#![deny(unsafe_code)]` at crate root with `#[allow(unsafe_code)]` scoped strictly to `export_plugin!(StructLensPlugin);`. All pane widths/weights, caps, and calendar constants extracted into named `const` items. `src/tests.rs` wrapped in `#[cfg(test)] mod unit { ... }`. Zero `serde_json::Value` on `pub fn`.
3. **Memory & CPU DoS Hardening:**
   - Enforce `args_json.len() <= MAX_TOOL_ARGS_BYTES` (`MAX_SCHEMA_BYTES + 4096`) BEFORE `serde_json::from_str`.
   - Enforce `MAX_SLICE_BYTES = 16 MiB`, `MAX_TOTAL_DECODED_BYTES = 2 MiB`, `MAX_RAW_HEX_PREVIEW_BYTES = 32`, `MAX_VALUE_DISPLAY_CHARS = 256`, `utf16*` capped at `MAX_BYTES_FIELD_LEN / 2` with `checked_mul(2)`.
   - Decouple formatted preview cap from logical cursor advance (so `png_chunk` on large `IDAT` advances cursor to exact `crc32`).
   - 3-color DFS with memoized max depth (`O(V + E)`) in `validate_schema` (prevents exponential DAG hang).
   - Count `eval_steps` before `when`, at every array iteration header, and at every struct entry; require strict forward progress (`cursor > iter_start_cursor`) in `repeat_until_eof`.
4. **JSON + TOML Dual-Parser Parity:** Custom `serde::de::Visitor` types (`IntLit(i128)` accepting integers or hex/dec strings, `ConditionValue`, `OffsetSpec`), `#[serde(deny_unknown_fields)]` on every AST struct, UTF-8 BOM `\u{FEFF}` stripping before JSON/TOML auto-detect, `BTreeMap` everywhere, duplicate parsed key rejection, `apply_schema.endian` accepts `["le", "little", "be", "big"]`.
5. **Dynamic Endianness & Unified Scoping:** Support both per-struct `endian` inheritance and `endian_switch: { field, le, be }` (enabling accurate LE + BE `elf64_header`). Unified lexical scope stack (`i128` + bit width + signedness), fresh frame per struct and array element, closed `FieldStatus` enum (`ok`/`mismatch`/`truncated`/`capped`/`unterminated`/`oob`/`error`), `mismatch` binds into scope, high-water-mark `bytes_consumed`, unconditional `restore_cursor` restoration.
6. **Accurate Formatters & Sanitization:** `unix_ts` in `i128` via `div_euclid`/`rem_euclid` clamped to years `0000..=9999`; `f32`/`f64` scientific notation + `NaN (0x...)`; `bitflags` `(val & mask) == mask` + `0x0 (NONE)`; `sanitize_single_line_text` on every string emitted into JSON/TOON/TUI.
7. **Viewport & Agent Ergonomics:** `VIEW_COLS = 64` (fits full MSVC PE headers), `Offset` pane `fixed(12)`, `> ` indicator on `Field` pane, linear `O(n)` narrowest-span cursor row match (never `partition_point`), cursor-anchored Raw Scalar Probe fallback, and `bytes_remaining` + `next_offset` + `tail_preview_hex` + `tail_preview_ascii` on `apply_schema`.
8. **Hardened Starter Templates:** 5-byte `elf64_header` magic (`7f 45 4c 46 02`) + dynamic `endian_switch`; `pe_header` with validated `e_lfanew` + `PE\0\0` matcher, `size_of_optional_header > 0` guard, and PE32/PE32+ conditional sub-structs; exact 100-byte `sqlite_header` with legal page-size enum (`1 -> 65536 (0x0001)`); `sqlite_btree_page` with `cell_pointers`; `png_ihdr` & `png_chunk` (known 4CC + 31-bit length matcher); `zip_local_header` (0-length `extra` ok); `tlv_stream`.
