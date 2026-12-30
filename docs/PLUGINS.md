# Plugins & C-ABI v3 SDK Guide

`hexing-unit` loads native dynamic libraries (`.so` on Linux, `.dylib` on macOS) over a versioned C-ABI (`HEXING_ABI_VERSION = 3`). One plugin simultaneously adds:

- An interactive **TUI view** (cycled via `v`)
- Direct **CLI commands** (`hexing-unit plugin <plugin_id> <tool> <file>`)
- **MCP tools** exposed automatically to AI agents (`<plugin_id>__<tool_name>`)

---

## Plugin discovery & precedence

When `plugins.auto_discover = true` (the default), `hexing-unit` scans directories in this order — **first matching plugin ID wins**, so local or user plugins cleanly override bundled ones:

1. Explicit `--plugin-dir <DIR>` flags (in CLI order)
2. `plugins.plugin_dirs` in `config.toml`
3. `$XDG_CONFIG_HOME/hexing-unit/plugins` (`~/.config/hexing-unit/plugins`)
4. `$XDG_DATA_HOME/hexing-unit/plugins` (`~/.local/share/hexing-unit/plugins`)
5. `<exe_dir>/plugins` (portable tarball layout)
6. `<prefix>/lib/hexing-unit/plugins` (system/prefix install layout)

Disable all dynamic plugins for a run with `--no-plugins`, or disable specific IDs via `plugins.disabled_plugins = ["plugin.disassembler"]` in `config.toml`.

---

## Bundled plugins

### `plugin.file_inspector` ([source](../plugins/file_inspector))
- `inspect` — one-shot triage (magic/MIME, ELF/PE/Mach-O arch/entry/hardening, entropy summary, crypto hits, string counts)
- `sections` — sections with per-section Shannon entropy, segments, imports, exports
- `va_to_offset` — bidirectional Virtual Address ↔ file offset translation
- `entropy` — sliding-window entropy anomalies + AES/SHA/MD5/ChaCha20/CRC32 constant scan
- `strings` — bounded ASCII, UTF-16LE, and UTF-16BE extractor with section tagging and substring filter

### `plugin.disassembler` ([source](../plugins/disassembler))
- `detect_arch` — container format, CPU architecture, entry point, executable regions
- `disasm_at` — up to 256 instructions at cursor/offset with branch & RIP-relative target resolution (x86/x86_64, ARM64, ARM/Thumb, RISC-V, MIPS)
- `find_prologues` — verified multi-architecture function prologue scanner
- `basic_blocks` — bounded local control-flow graph (`blocks[]` + `edges[]`)

### `plugin.struct_lens` ([source](../plugins/struct_lens))
- `list_templates` — list built-in RE struct templates and check which match the current offset
- `validate_schema` — stateless syntax, cycle, and scope validation for custom JSON/TOML schemas
- `apply_schema` — evaluate a template or custom schema (scalars, strings, arrays, nested structs, enums, bitflags, conditionals, pointer jumps)

---

## Writing a plugin in Rust

Use [`crates/hexing-plugin-sdk`](../crates/hexing-plugin-sdk) — it provides the `HexingPlugin` trait, panic-safe FFI trampolines, owned slice management, and `ByteSource` for random-access host reads.

### 1. `Cargo.toml`

```toml
[package]
name = "hexing-plugin-example"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
hexing-plugin-sdk = { path = "path/to/hexing-unit/crates/hexing-plugin-sdk" }
```

### 2. Implement `HexingPlugin` and export the vtable

```rust
use hexing_plugin_sdk::abi::FFIPaneMetadata;
use hexing_plugin_sdk::{
    export_plugin, HexingPlugin, PluginManifestSpec, ToolContext, TransformContext,
};

static PANES: &[FFIPaneMetadata] = &[
    FFIPaneMetadata::proportional("summary", "Summary", 1, false),
];

const SCHEMA: &str = r#"{
  "tools": [
    {
      "name": "count_zeros",
      "description": "Count zero bytes in the active slice and report total file size.",
      "slice_policy": "cursor_slice",
      "inputSchema": {
        "type": "object",
        "properties": {},
        "additionalProperties": false
      }
    }
  ]
}"#;

#[derive(Default)]
struct MagicCounter {
    lines: Vec<String>,
    agent_text: String,
}

impl HexingPlugin for MagicCounter {
    fn manifest() -> PluginManifestSpec {
        PluginManifestSpec {
            id: "plugin.magic_counter",
            name: "Magic Counter",
            description: "Example C-ABI v3 plugin with random-access ByteSource reads.",
            panes: PANES,
            mcp_tool_json_schema: SCHEMA,
        }
    }

    fn transform(&mut self, ctx: TransformContext<'_>) -> Result<(), String> {
        let total = ctx.source.total_len();
        self.lines = vec![format!("file_size = {total} bytes, cursor = 0x{:x}", ctx.cursor_offset)];
        self.agent_text = self.lines.join("\n");
        Ok(())
    }

    fn line_count(&self) -> usize { self.lines.len() }
    fn get_pane_line(&self, _pane: usize, line: usize) -> Option<&str> {
        self.lines.get(line).map(String::as_str)
    }
    fn get_agent_representation(&self) -> &str { &self.agent_text }

    fn invoke_tool(&self, ctx: ToolContext<'_>) -> Result<String, String> {
        let zeros = ctx.bytes.iter().filter(|&&b| b == 0).count();
        Ok(format!(
            r#"{{"offset": {}, "zeros": {}, "file_size": {}}}"#,
            ctx.offset,
            zeros,
            ctx.source.total_len()
        ))
    }
}

export_plugin!(MagicCounter);
```

### 3. Build & load

```sh
cargo build --release
hexing-unit --plugin-dir target/release plugins
```

### Random access on huge files (`ByteSource`)

Both `TransformContext.source` and `ToolContext.source` wrap the C-ABI v3 `FFIByteSource` callback (`read_at`). Instead of forcing the host to allocate and copy a gigabyte file into memory, call `ctx.source.read_at(offset, &mut buf)` or `ctx.source.read_exact_at(offset, &mut buf)` to seek directly to section tables, strings, or code regions inside `snapshot`, `mmap`, `pread`, or `derived://` slots.

### Writing plugins in C / C++ / Zig

Any language that can export a C symbol named `HEXING_PLUGIN_VTABLE` matching [`FFIPluginVTable`](../crates/hexing-plugin-sdk/src/abi.rs) (`abi_version = 3`) works directly with zero Rust dependency.
