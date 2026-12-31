# Usage Guide (TUI, CLI & Config)

Quick reference for day-to-day reverse engineering in the TUI and CLI.

## TUI keybindings

Run `hexing-unit [FILE]` (or `hexing-unit` with no arguments to open the welcome screen and use `Ctrl+p`). Press `?` anytime inside the app for the live keymap.

### Navigation & views
| Key | Action |
| --- | --- |
| `h` `j` `k` `l` / Arrows | Move cursor |
| `Ctrl+d` / `Ctrl+u` | Page down / up |
| `gg` / `G` | Jump to start / end of file |
| `:` | Go to offset (decimal, `0x` hex, `KiB`/`MiB`, or `+`/`-` relative delta) |
| `v` | Cycle views (`Hex` → `Plain Text` → loaded C-ABI plugins) |
| `i` | Toggle bottom Live Data Inspector (`u8`–`u64`, `i8`–`i64`, `f32`/`f64`, LE/BE, UTF-8) |
| `q` | Quit |

### Search, slots, diffs & transforms
| Key | Action |
| --- | --- |
| `/` | Search (regex, literal, or masked hex like `48 8b ?? 4? c3`) |
| `n` / `N` | Next / previous match |
| `g /` | Open searchable matches picker |
| `g S` | Cross-slot search across all open files |
| `Ctrl+p` | Fuzzy file picker (opens selection in a new slot) |
| `g s` / `]s` / `[s` | Slot switcher / next slot / previous slot (`g x` closes slot) |
| `g d` / `]d` / `[d` | Inline diff against another slot / jump to next or previous diff |
| `g t` | Open carve & transform modal (`derived://` virtual slot) |
| `m` / `g m` | Pin region at cursor / open pins picker |
| `Esc` | Dismiss active modal, inspector, or diff overlay |

---

## CLI commands

All subcommands accept global backing flags (`--backing`, `--max-memory`), plugin flags (`--plugin-dir`, `--no-plugins`), and `--format human|toon|json` where applicable.

```sh
# Bounded hex / plain-text / plugin dump
hexing-unit dump target.bin -o 0x0 -l 256

# Read context window [offset - B, offset + A) around an anchor
hexing-unit context target.bin -o 0x401000 -B 32 -A 64

# Search: regex (default), literal (-F), or masked hex (--hex)
hexing-unit search --hex '48 8b ?? 4? c3' -C 16 target.bin
hexing-unit search -F 'AES_key' firmware.bin

# Streaming binary diff (exit 0 = equal, 1 = differs)
hexing-unit diff a.bin b.bin --max-diffs 50

# Carve & transform bytes (repeatable -s steps)
hexing-unit derive sample.bin -o 0x400 -l 0x800 -s xor:5a -s zlib --out stage2.bin
hexing-unit derive sample.bin -o 0x400 -l 64 -s base64 --raw

# Plugins
hexing-unit plugins
hexing-unit plugin plugin.file_inspector inspect target.bin -f toon
hexing-unit plugin plugin.disassembler disasm_at target.bin -o 0x1000 --arg count=32
```

### `derived://` virtual slots & transform steps

Carving and decoding a byte range mounts the output in memory as a virtual `derived://` slot (no temp files on disk) that supports search, diff, the data inspector, and every loaded C-ABI plugin. Supported in TUI (`g t`), CLI (`derive -s ...`), and MCP (`derive_slot`):

| Step | Example | What it does |
| --- | --- | --- |
| `slice` | `slice:16:64` | Sub-slice `[start, start+len)` |
| `xor` | `xor:5a` / `xor:deadbeef` | Repeating-key XOR |
| `rot` | `rot:13` | Byte-wise modular add (`+N mod 256`) |
| `rol` / `ror` | `rol:3` / `ror:5` | Per-byte bit rotate left/right |
| `zlib` / `gzip` / `deflate` | `zlib` | Bounded decompression (zip-bomb capped) |
| `base64` | `base64` | Standard / URL-safe Base64 decode |
| `hex_decode` | `hex_decode` | Hex ASCII to raw bytes |

---

## File backing & RAM control

| Flag | Behavior |
| --- | --- |
| `--backing auto` | Default. Uses `snapshot` (1× RAM) up to `--max-memory` (default `256MB`), then `mmap`, falling back to `pread`. |
| `--backing snapshot` | Loads file into a heap buffer (fast random access, 1× file size in RAM). |
| `--backing mmap` | Memory-mapped I/O (`--preload` hints OS read-ahead). |
| `--backing pread` | Positional OS reads — constant RAM even on multi-GB images (`--no-mmap` forces this over `mmap`). |

---

## Configuration

`hexing-unit` layers `embedded defaults < ~/.config/hexing-unit/config.toml < CLI flags`.

```sh
hexing-unit config init          # Write editable default config.toml
hexing-unit config path          # Show resolved config path
hexing-unit config show          # Print effective merged config
```

Custom Vim colorschemes (`--theme`) and Vim-style keymaps (`--keymap`) can be configured in `config.toml` or passed on the command line.
