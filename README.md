<p align="center">
  <img src="assets/banner.webp" alt="hexing-unit — Rust binary workbench for humans and AI agents" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/izo0x90/hexing-unit/actions/workflows/ci.yml"><img src="https://github.com/izo0x90/hexing-unit/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/izo0x90/hexing-unit/releases"><img src="https://img.shields.io/github/v/release/izo0x90/hexing-unit?include_prereleases" alt="Release" /></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0" /></a>
</p>

**hexing-unit** is a native Rust reverse-engineering workbench built for both humans and AI agents. One binary gives you an interactive TUI, a scriptable CLI, and a stdio MCP server — all wired into the same zero-copy file engine and an extensible C-ABI plugin architecture.

Open gigabyte binaries without turning your laptop into a space heater, hand an AI agent real binary-analysis tools instead of `xxd | head`, and drop in native plugins that show up everywhere at once: TUI views, CLI commands, and MCP tools.

---



https://github.com/user-attachments/assets/3eea5bc0-3674-486e-88cb-2af68bf8a857



## Install

### Linux & macOS (binary + bundled plugins)

```sh
curl -fsSL https://raw.githubusercontent.com/izo0x90/hexing-unit/main/install.sh | sh
```

Verifies the SHA-256 checksum and installs:
- `hexing-unit` → `~/.local/bin/hexing-unit`
- Bundled plugins (`file_inspector`, `disassembler`, `struct_lens`) → `~/.local/share/hexing-unit/plugins/`

Flags: `--version v0.1.0`, `--prefix /usr/local`, `--no-plugins`, `--plugins-only`. Verify everything loaded with `hexing-unit plugins`.

### Build from source

Requires Rust (2024 edition) and a C compiler (for Capstone inside the disassembler plugin):

```sh
git clone https://github.com/izo0x90/hexing-unit.git
cd hexing-unit
cargo build --release --workspace
```

The binary lands at `target/release/hexing-unit` and the plugins at `target/release/libhexing_plugin_*.{so,dylib}`. Copy the plugins to `~/.local/share/hexing-unit/plugins/` or pass `--plugin-dir target/release`.

---

## Built for AI agents (MCP + CLI)

Most agents trying to reverse a binary end up piping `xxd` into shell loops and burning half their context window on hex dumps and JSON wrappers. `hexing-unit` gives them a real stateful workbench over stdio MCP (or one-shot `-f toon` CLI calls):

- **Pure-TOON v4.4 output** — compact tabular wire format instead of repetitive JSON, so context goes to reversing binaries rather than parsing punctuation.
- **Stateful multi-slot sessions & `derived://` slots** — open multiple binaries at once, diff them, search with masked hex (`48 8b ?? 4? c3`), or carve and decode an embedded payload (`xor`, `zlib`, `gzip`, `base64`, `rot`, etc.) straight into an in-memory `derived://` virtual slot (no temp files on disk). Every built-in tool and every loaded plugin treats a `derived://` slot like a real file.
- **Workspace sandboxing** — `--workspace <DIR>` confines file access to the target directory by default.

Add it to Claude Code, Cursor, Codex, or any MCP client:

```json
{
  "mcpServers": {
    "hexing-unit": {
      "command": "hexing-unit",
      "args": ["--mcp", "--workspace", "."]
    }
  }
}
```

Have your agent self-orient in one command (emits the full compact TOON reference for every built-in tool, transform op, and loaded plugin):

```sh
hexing-unit --agent-help
```

→ **[Agent & MCP Guide](docs/MCP.md)** for full tool list, backing flags for huge files, and typical agent workflows.

---

## Extensible by design (C-ABI v3 plugins)

`hexing-unit` isn't a closed box. Every plugin is a dynamic shared library (`.so` / `.dylib`) exporting a single C-ABI v3 vtable — write one in Rust with [`hexing-plugin-sdk`](crates/hexing-plugin-sdk) (or plain C / C++ / Zig) and it automatically registers across all three modalities:

1. **TUI** — adds a live interactive view (`v` cycles through it)
2. **CLI** — callable directly via `hexing-unit plugin <id> <tool> <file>`
3. **MCP** — every plugin tool shows up automatically in `tools/list` for AI agents

Plugins work identically on disk files and in-memory `derived://` carved buffers (for example: carve an XOR+zlib payload out of firmware, mount it as `derived://`, and immediately run `file_inspector`, `disassembler`, or `struct_lens` on it). And plugins don't get stuck behind a 1 MiB slice cap: the host passes a random-access `ByteSource` (`read_at`) across FFI, so a plugin can read headers, strings, or code anywhere inside a 1 GiB file without pulling it into RAM.

### Bundled plugins

All three ship in the release tarball and auto-discover from `--plugin-dir`, `~/.config/hexing-unit/plugins`, `~/.local/share/hexing-unit/plugins`, `<exe_dir>/plugins`, or `<prefix>/lib/hexing-unit/plugins`:

| Plugin | What it adds (TUI + CLI + MCP) |
| --- | --- |
| `plugin.file_inspector` | Front-door triage (`inspect`, `sections`, `va_to_offset`, `entropy`, `strings`) — ELF/PE/Mach-O headers & hardening, VA↔offset mapping, sliding-window entropy, crypto constants (AES/SHA/MD5/ChaCha20/CRC32), ASCII/UTF-16 strings |
| `plugin.disassembler` | Multi-arch Capstone disassembler (`detect_arch`, `disasm_at`, `find_prologues`, `basic_blocks`) — x86/x86_64, ARM64, ARM/Thumb, RISC-V, MIPS, branch resolution, local CFG recovery |
| `plugin.struct_lens` | Declarative struct & template engine (`list_templates`, `apply_schema`, `validate_schema`) — JSON/TOML schemas with built-in RE templates, enums, bitflags, conditionals, and pointer jumps |

### Write your own in Rust

Implement [`HexingPlugin`](crates/hexing-plugin-sdk/src/lib.rs) and export the vtable in one macro call (`export_plugin!(MyPlugin);`):

- **[Plugin & SDK Guide](docs/PLUGINS.md)** — discovery paths, C-ABI v3 `ByteSource` random access, and a minimal working plugin skeleton.
- **[`crates/hexing-plugin-sdk`](crates/hexing-plugin-sdk)** — panic-safe FFI trampolines, `ByteSource`, and text helpers.
- **Reference plugins** — [`plugins/file_inspector`](plugins/file_inspector), [`plugins/disassembler`](plugins/disassembler), [`plugins/struct_lens`](plugins/struct_lens).

---

## RAM-budgeted file loading

You decide how much memory opening a huge binary is allowed to spend — no surprises, no accidental OOMs:

- `--backing auto` *(default)* — picks `snapshot` (1× RAM copy) under `--max-memory` (default `256MB`), `mmap` above it, or falls back to `pread`.
- `--backing pread` — constant RAM regardless of file size (opens a 1 GiB+ image instantly).
- `--backing mmap` / `--snapshot` — force memory-mapped I/O or a full RAM snapshot when you want zero syscall latency.

---

## Quick start (TUI & CLI)

```sh
# Open the interactive TUI (or run with no args for the welcome screen)
hexing-unit target.bin

# Bounded hex dump
hexing-unit dump firmware.bin -o 0x1000 -l 256

# Masked hex search with 16 bytes of context (exit 0 = hit, 1 = miss)
hexing-unit search --hex '48 8b ?? 4? c3' -C 16 target.bin

# Streaming SIMD binary diff (exit 0 = equal, 1 = differs)
hexing-unit diff patched.bin original.bin

# Carve & decode an obfuscated stage in one pipeline
hexing-unit derive sample.bin -o 0x400 -l 0x800 -s xor:5a -s zlib --out stage2.bin

# Run any plugin tool from the shell (formats: human | toon | json)
hexing-unit plugin plugin.file_inspector inspect target.bin -f toon
```

Essential TUI keys (Vim nav `h`/`j`/`k`/`l`, `Ctrl+d`/`Ctrl+u`, `gg`/`G`): `v` cycle views/plugins · `i` live data inspector · `/` search · `:` jump offset · `Ctrl+p` fuzzy picker · `g s` / `]s` switch slots · `g d` / `]d` inline diff · `g t` carve & transform · `?` full help.

---

## Docs

- **[Usage Guide](docs/USAGE.md)** — TUI keybindings, CLI commands, `derived://` transform pipelines, backing modes, and config.
- **[Agent & MCP Guide](docs/MCP.md)** — MCP setup, Pure-TOON workflow, multi-slot analysis, and sandboxing.
- **[Plugins & SDK Guide](docs/PLUGINS.md)** — bundled plugins, discovery precedence, and writing a C-ABI v3 plugin with `hexing-plugin-sdk`.

---

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
