<p align="center">
  <img src="assets/banner.svg" alt="hexing-unit — Digital eyes for you and your agents" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/izo0x90/hexing-unit/actions/workflows/ci.yml"><img src="https://github.com/izo0x90/hexing-unit/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/izo0x90/hexing-unit/releases"><img src="https://img.shields.io/github/v/release/izo0x90/hexing-unit?include_prereleases" alt="Release" /></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0" /></a>
</p>

**hexing-unit** is a native Rust reverse-engineering workbench for humans and AI agents. One binary gives you an interactive TUI, a scriptable CLI, and a stdio MCP server — all running on the same file engine and native C-ABI plugin system.

Open a 1 GiB firmware image without eating your RAM, inspect headers and entropy, disassemble x86/ARM64/RISC-V/MIPS, overlay binary structs, carve and decode embedded payloads, diff slots side by side, or hand the exact same workbench to an AI agent over MCP.

---

## Install

### Linux & macOS (binary + bundled plugins)

```sh
curl -fsSL https://raw.githubusercontent.com/izo0x90/hexing-unit/main/install.sh | sh
```

This verifies the release SHA-256 checksum and installs:
- `hexing-unit` → `~/.local/bin/hexing-unit`
- Bundled plugins (`file_inspector`, `disassembler`, `struct_lens`) → `~/.local/share/hexing-unit/plugins/`

Useful installer flags: `--version v0.1.0`, `--prefix /usr/local`, `--no-plugins`, `--plugins-only`.

Check that everything loaded:

```sh
hexing-unit plugins
```

### Build from source

Requires Rust (2024 edition) and a C compiler (for Capstone inside the disassembler plugin):

```sh
git clone https://github.com/izo0x90/hexing-unit.git
cd hexing-unit
cargo build --release --workspace
```

The binary lands in `target/release/hexing-unit` and the three plugins in `target/release/libhexing_plugin_*.{so,dylib}`. Copy the plugins to `~/.local/share/hexing-unit/plugins/` or pass `--plugin-dir target/release`.

---

## How it works

- **You control how big files load.** Pick `--backing auto` (default), `snapshot` (1× RAM heap copy), `mmap`, or `pread` (constant RAM — opens multi-gigabyte files immediately), and cap memory with `--max-memory 256MB`.
- **Same workbench everywhere.** Multi-file slots, masked hex/regex search, SIMD streaming diff, live scalar data inspector, and virtual `derived://` buffers (`slice`, `xor`, `rot`/`rol`/`ror`, `zlib`/`gzip`/`deflate`, `base64`, `hex_decode`) work across TUI, CLI, and MCP.
- **Native C-ABI v3 plugins without small-buffer caps.** Plugins get random-access `read_at` callbacks backed by the host engine, so triaging or disassembling inside a 1 GiB binary never forces the file into RAM.
- **Token-lean MCP.** MCP responses use Pure-TOON v4.4 instead of bloated JSON wrappers, so agents spend context reversing binaries rather than parsing boilerplate.

---

## Quick start (TUI & CLI)

### Interactive TUI

```sh
hexing-unit target.bin
```

Essential keys (Vim-style navigation with `h`/`j`/`k`/`l`, `Ctrl+d`/`Ctrl+u`, `gg`/`G`):

| Key | Action |
| --- | --- |
| `v` | Cycle views (`Hex` → `Plain Text` → `Disassembler` → `File Inspector` → `Struct Lens`) |
| `i` | Toggle live Data Inspector (`u8`–`u64`, `i8`–`i64`, `f32`/`f64`, LE/BE, UTF-8) |
| `/` | Search (regex, literal, or masked hex like `48 8b ?? 4? c3`); `n`/`N` step, `g/` picker |
| `:` | Jump to offset (decimal, `0x` hex, or `+`/`-` relative) |
| `Ctrl+p` | Fuzzy file picker (opens files in new slots) |
| `g s` / `]s` / `[s` | Switch open slots (`g x` closes current slot) |
| `g d` / `]d` / `[d` | Inline diff against another slot and jump between diffs |
| `g t` | Carve & transform bytes into a live `derived://` slot (`xor`, `zlib`, `base64`, etc.) |
| `m` / `g m` | Pin regions and jump between pins |
| `?` | Full interactive keybinding reference |

### CLI

```sh
# Bounded hex dump
hexing-unit dump firmware.bin -o 0x1000 -l 256

# Masked hex search with 16 bytes of context (exit 0 = hit, 1 = miss)
hexing-unit search --hex '48 8b ?? 4? c3' -C 16 target.bin

# Streaming binary diff (exit 0 = identical, 1 = differs)
hexing-unit diff patched.bin original.bin

# Carve an obfuscated stage and decode it in a pipeline
hexing-unit derive sample.bin -o 0x400 -l 0x800 -s xor:5a -s zlib --out stage2.bin

# Run a plugin tool directly (formats: human | toon | json)
hexing-unit plugin plugin.file_inspector inspect target.bin -f toon
```

---

## For AI agents

`hexing-unit` is built to be driven directly by coding and RE agents over **MCP** (stateful multi-slot sessions) or **CLI** (one-shot commands with `-f toon`).

### 1. Install & verify

```sh
curl -fsSL https://raw.githubusercontent.com/izo0x90/hexing-unit/main/install.sh | sh
hexing-unit plugins
```

### 2. Wire up the MCP server

Add `hexing-unit` to your MCP client config (Claude Code, Cursor, Codex, etc.):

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

- `--workspace <DIR>` confines all file access to that directory tree. Pass `--allow-outside-workspace` only if you intentionally want unrestricted paths.
- Add `--max-memory 256MB` or `--backing pread` if the agent will touch huge binaries.
- Pass `--structured-content` if your MCP client expects JSON `structuredContent` alongside the TOON text response.

### 3. Self-orientation in one command

Agents can read the entire compact tool, DSL, and loaded-plugin reference in a single call:

```sh
hexing-unit --agent-help
```

This outputs Pure-TOON v4.4 covering every built-in MCP tool, CLI command, `derived://` transform step, and every tool exported by whatever C-ABI plugins are currently loaded.

---

## Bundled plugins

All three plugins ship with release archives and load automatically from `~/.config/hexing-unit/plugins`, `~/.local/share/hexing-unit/plugins`, `<exe_dir>/plugins`, or `<prefix>/lib/hexing-unit/plugins` (in that priority order, after any `--plugin-dir` CLI flag).

| Plugin ID | What it adds (TUI view + CLI + MCP tools) |
| --- | --- |
| `plugin.file_inspector` | Container triage (`inspect`, `sections`, `va_to_offset`, `entropy`, `strings`) — ELF/PE/Mach-O headers, hardening flags, VA↔offset translation, sliding-window Shannon entropy, crypto constant detection (AES/SHA/MD5/ChaCha20/CRC32), ASCII/UTF-16 strings |
| `plugin.disassembler` | Multi-arch Capstone disassembler (`detect_arch`, `disasm_at`, `find_prologues`, `basic_blocks`) — x86, x86_64, ARM64, ARM/Thumb, RISC-V, MIPS, branch resolution, local CFG recovery |
| `plugin.struct_lens` | Declarative binary struct overlay engine (`list_templates`, `apply_schema`, `validate_schema`) — JSON/TOML schemas with embedded RE templates, enums, bitflags, conditionals, and pointer jumps |

Want to build your own plugin? See [`crates/hexing-plugin-sdk`](crates/hexing-plugin-sdk) for the C-ABI v3 contract and panic-safe FFI helpers.

---

## Configuration

Export an editable default config (including theme, keymap, hex width, MCP read caps, and RAM budgets):

```sh
hexing-unit config init
hexing-unit config show
```

---

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
