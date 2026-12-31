# AI Agent & MCP Guide

`hexing-unit` speaks MCP (Model Context Protocol) over stdio JSON-RPC and formats tool outputs in **Pure-TOON v4.4** — a compact tabular text format designed to keep token burn low during reverse-engineering sessions.

## Setup

### MCP client config

Works with Claude Code, Cursor, Codex, and any stdio MCP host:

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

Useful optional flags in `args`:
- `--backing pread` or `--max-memory 256MB` — safe defaults when inspecting multi-gigabyte images.
- `--max-read-bytes 1MiB` — raise/lower the single-call raw byte read cap (default `64KiB`).
- `--plugin-dir /path/to/plugins` — load extra C-ABI plugins on top of auto-discovered ones.
- `--structured-content` — also emit JSON `structuredContent` alongside TOON text if your host requires it.
- `--allow-outside-workspace` — lift `--workspace` confinement (off by default).

### One-shot self-orientation

Any agent (or prompt) can run:

```sh
hexing-unit --agent-help
```

This prints a compact Pure-TOON reference covering every built-in MCP tool, CLI command, `derived://` transform step, and every tool exported by currently loaded plugins.

---

## Built-in MCP tools

| Category | Tools |
| --- | --- |
| **Workspace & slots** | `list_workspace_files`, `open_file`, `close_slot`, `list_slots`, `slot_info`, `file_info`, `switch_slot` |
| **Reading & navigation** | `read_bytes`, `read_context`, `read_viewport`, `navigate_offset`, `pin_region`, `unpin_region` |
| **Search & diff** | `search` (regex / literal / masked hex, single or `all_slots`, optional `context_bytes`), `search_history`, `compare_slots` |
| **Carving & transforms** | `derive_slot` (carves/decodes bytes into in-memory `derived://` virtual slots — searchable, diffable, and inspectable by every plugin with zero temp files) |
| **Views & plugins** | `list_available_views`, `switch_view`, plus every loaded plugin tool exposed directly as `<plugin_id>__<tool_name>` |

---

## Typical agent RE workflow

1. **Discover & open:** `list_workspace_files` → `open_file` (returns `slot_id`, size, and backing mode).
2. **Triage in one call:** Call `plugin.file_inspector__inspect` on the slot — gets format (ELF/PE/Mach-O), arch, entry point, mitigations, entropy anomalies, and crypto constants.
3. **Locate targets:** Use `plugin.file_inspector__sections`, `plugin.file_inspector__strings` (with `filter`), `plugin.file_inspector__va_to_offset`, or masked hex `search` (`--hex`-style `48 8b ?? 4? c3` with `context_bytes`).
4. **Disassemble or parse structs:** Call `plugin.disassembler__disasm_at` / `basic_blocks` / `find_prologues`, or `plugin.struct_lens__apply_schema` with a built-in template or custom JSON/TOML struct definition.
5. **Unpack embedded stages:** Call `derive_slot` with ordered `steps` (e.g. `xor:5a` → `zlib`) to mount the decoded payload as a new `derived://` slot, then run `inspect`, `disasm_at`, `search`, or `compare_slots` directly on it.

Because plugin tools are invoked directly with `slot_id` and `offset`, the agent never needs to switch TUI views or copy bytes out through a shell.
