//! Single-source-of-truth capability registry driving CLI help footers,
//! `--agent-help` TOON reference output, and dynamic MCP `initialize.instructions`.
//!
//! Each [`CapabilityMeta`] entry links CLI commands, MCP tool names, and live
//! [`AppAction`] identifiers (never hardcoded key strings) so documentation across
//! human CLI, agent CLI, MCP, and TUI never drifts.

use std::fmt::Write;
use std::path::Path;

use crate::app_config::McpConfig;
use crate::config::{
    AppAction, AGENT_HELP_INIT_CAP, CLI_FOOTER_INIT_CAP, MCP_INSTRUCTIONS_INIT_CAP,
};
use crate::mcp::sanitize_plugin_id;
use crate::plugin::PluginToolSpec;
use crate::toon::ToonWriter;

/// Canonical metadata for a single cross-modality capability.
#[derive(Debug, Clone, Copy)]
pub struct CapabilityMeta {
    pub id: &'static str,
    pub cli_command: Option<&'static str>,
    pub mcp_tool: Option<&'static str>,
    pub tui_action: Option<AppAction>,
    pub summary: &'static str,
    pub human_hint: &'static str,
    pub agent_hint: &'static str,
}

const CORE_CAPABILITIES: &[CapabilityMeta] = &[
    CapabilityMeta {
        id: "open_inspect",
        cli_command: Some("hexing-unit <file>"),
        mcp_tool: Some("open_file"),
        tui_action: Some(AppAction::ToggleFuzzyFinder),
        summary: "Open a file into a slot for interactive hex/text/plugin inspection",
        human_hint: "Run `hexing-unit <file>` or press file-picker key in TUI",
        agent_hint: "Call `open_file` (optional `view_id` switches view atomically) to acquire a `slot_id`",
    },
    CapabilityMeta {
        id: "dump_view",
        cli_command: Some("hexing-unit dump <file> [--offset N] [--length N] [--width N] [--view ID] [--format human|toon|json]"),
        mcp_tool: Some("read_viewport"),
        tui_action: Some(AppAction::ToggleViewMode),
        summary: "Render bounded hex, plain-text, or plugin view of a file slice",
        human_hint: "Stream hex or text slices cleanly to stdout (`-o 0x100 -l 256`)",
        agent_hint: "Prefer `read_bytes`/`read_context` for raw bytes; use `read_viewport` for formatted panes/plugin views",
    },
    CapabilityMeta {
        id: "read_bytes",
        cli_command: Some("hexing-unit dump <file> --format toon|json"),
        mcp_tool: Some("read_bytes"),
        tui_action: None,
        summary: "Read bounded raw bytes as lowercase hex and printable ASCII preview",
        human_hint: "Use `hexing-unit dump <file> -o 0x0 -l 64 --format toon`",
        agent_hint: "Fastest token-efficient way to inspect exact headers or structs",
    },
    CapabilityMeta {
        id: "read_context",
        cli_command: Some("hexing-unit context <file> -o <OFFSET> [-B N] [-A N] [--format human|toon|json]"),
        mcp_tool: Some("read_context"),
        tui_action: None,
        summary: "Read a bounded before/after byte context window around an anchor offset (or slot cursor)",
        human_hint: "Use `hexing-unit context <file> -o 0x100 -B 64 -A 64` to inspect bytes surrounding an offset",
        agent_hint: "Call `read_context` (omitting `offset` reads around the slot cursor) for clean before/after hex+ASCII windows",
    },
    CapabilityMeta {
        id: "search",
        cli_command: Some("hexing-unit search <pattern> <file...> [--hex|--literal] [-i] [-C N] [--offset N] [--length N] [--max-matches N]"),
        mcp_tool: Some("search"),
        tui_action: Some(AppAction::Search),
        summary: "Stream-search single or multiple files with regex, literal, or masked-wildcard hex patterns + optional match context",
        human_hint: "Exit 0 = match found, 1 = no matches, 2 = error; supports `--hex '48 8b ?? 4? c3'`, `-C 16` context, and `-F/--literal`",
        agent_hint: "Supports masked hex (`??`, `?`, `4?`, `?5`, `0x4?`, `\\x48\\x??`) and `context_bytes` (0..=512); starts at 0/EOF unless `from_cursor: true`",
    },
    CapabilityMeta {
        id: "search_history",
        cli_command: None,
        mcp_tool: Some("search_history"),
        tui_action: Some(AppAction::Search),
        summary: "Inspect or clear per-slot stateful search history (queries, counts, resume cursors)",
        human_hint: "Press `/` in TUI and use Up/Down or Ctrl-P/Ctrl-N to recall previous queries for the active slot",
        agent_hint: "Call `search_history` (or check `slot_info` preview) to recall prior searches and `next_offset` resume cursors without re-scanning",
    },
    CapabilityMeta {
        id: "cross_slot_search",
        cli_command: Some("hexing-unit search <pattern> <file1> <file2>"),
        mcp_tool: Some("search"),
        tui_action: Some(AppAction::CrossSlotSearch),
        summary: "Search across all open slots concurrently with unified result offsets",
        human_hint: "Pass multiple files to `hexing-unit search` or press `gS` in TUI",
        agent_hint: "Pass `slot_ids` array or `scope: \"all_slots\"` to `search` (with optional `context_bytes`)",
    },
    CapabilityMeta {
        id: "diff",
        cli_command: Some("hexing-unit diff <file_a> <file_b> [--offset-a N] [--offset-b N] [--max-diffs N] [--format human|toon|json]"),
        mcp_tool: Some("compare_slots"),
        tui_action: Some(AppAction::CompareSlots),
        summary: "SIMD-accelerated streaming binary diff between two files or open slots",
        human_hint: "Exit 0 = identical, 1 = differences found, 2 = error; TUI `gd`/`]d`/`[d` highlights Hex/Symbol diffs inline (`Esc`/`Ctrl-c` clears)",
        agent_hint: "Use `compare_slots` with `slot_a`/`slot_b` and resume via `next_offset_a`/`next_offset_b`",
    },
    CapabilityMeta {
        id: "workspace_files",
        cli_command: None,
        mcp_tool: Some("list_workspace_files"),
        tui_action: Some(AppAction::ToggleFuzzyFinder),
        summary: "List files inside the confined workspace honoring `.gitignore` and depth/entry bounds",
        human_hint: "Open the TUI fuzzy file picker to browse workspace files",
        agent_hint: "Call `list_workspace_files` before `open_file` when discovering workspace paths",
    },
    CapabilityMeta {
        id: "slot_info",
        cli_command: None,
        mcp_tool: Some("slot_info"),
        tui_action: None,
        summary: "Inspect metadata for one open slot (size, cursor, view, backing, freshness, pins, recent search history)",
        human_hint: "Status bar displays active slot path, size, cursor offset, and view mode",
        agent_hint: "Call `slot_info` (or `file_info` / `list_slots`) to check `stale`, `file_size`, `cursor_offset`, `pins`, and `search_history`",
    },
    CapabilityMeta {
        id: "navigate_goto",
        cli_command: None,
        mcp_tool: Some("navigate_offset"),
        tui_action: Some(AppAction::OpenGotoPrompt),
        summary: "Jump directly to an exact hex/decimal/unit offset or relative delta",
        human_hint: "Press `:` in TUI and enter `0x1000`, `4096`, `4KiB`, `+64`, or `-0x10`",
        agent_hint: "Call `navigate_offset` with `offset` (and optional `slot_id`); works identically on Focus and Ambient slots",
    },
    CapabilityMeta {
        id: "pin_region",
        cli_command: None,
        mcp_tool: Some("pin_region"),
        tui_action: Some(AppAction::TogglePinRegion),
        summary: "Pin a hot byte region in RAM for zero-I/O reads and quick bookmark jumping",
        human_hint: "Press `m` to pin the current region and `gm` to jump between pins",
        agent_hint: "Pin frequently inspected headers/tables with `pin_region`; release with `unpin_region`",
    },
    CapabilityMeta {
        id: "plugins",
        cli_command: Some("hexing-unit plugins [--format human|toon|json]"),
        mcp_tool: Some("list_available_views"),
        tui_action: Some(AppAction::ToggleViewMode),
        summary: "List built-in views and dynamically loaded C-ABI plugins with their tools",
        human_hint: "Run `hexing-unit plugins` or press `<Space>p` in TUI",
        agent_hint: "All loaded plugin tools appear directly in MCP `tools/list`; call them on any `slot_id` without switching views",
    },
    CapabilityMeta {
        id: "plugin_tool",
        cli_command: Some("hexing-unit plugin <plugin_or_view> <tool> [file] [--offset N] [--length N] [--arg k=v | --args-json JSON]"),
        mcp_tool: Some("<plugin_id>__<tool_name>"),
        tui_action: None,
        summary: "Invoke a loaded C-ABI plugin tool directly on a bounded file slice",
        human_hint: "Run `hexing-unit plugin <id> <tool> <file>` to invoke any plugin analyzer from the shell",
        agent_hint: "Call plugin tools directly via MCP `tools/call` with optional `slot_id`, `offset`, `length`",
    },
    CapabilityMeta {
        id: "config",
        cli_command: Some("hexing-unit config <init|path|show>"),
        mcp_tool: None,
        tui_action: None,
        summary: "Inspect resolved config path, dump effective TOML, or export editable defaults",
        human_hint: "Run `hexing-unit config init` to export defaults; `config init --force` recovers a broken config",
        agent_hint: "Layered precedence: embedded defaults < config.toml < CLI flags (`--config`, `--hex-width`, `--plugin-dir`, `--no-plugins`)",
    },
    CapabilityMeta {
        id: "derive",
        cli_command: Some("hexing-unit derive <FILE> [-o OFF] [-l LEN] [--step SPEC]... [--max-output SIZE] [--raw | --out PATH [--force]] [--format human|toon|json]"),
        mcp_tool: Some("derive_slot"),
        tui_action: Some(AppAction::OpenDeriveModal),
        summary: "Carve and transform bytes (slice, xor, rot, rol, ror, zlib, gzip, deflate, base64, hex_decode) into a derived:// slot",
        human_hint: "Press `gt` in TUI or run `hexing-unit derive file.bin -o 0x40 -l 256 --step base64 --step gzip`",
        agent_hint: "Use MCP `derive_slot` with `op` or ordered `steps` (1..=8) to create RAM-budgeted derived:// slots searchable & diffable across all tools",
    },
    CapabilityMeta {
        id: "data_inspector",
        cli_command: None,
        mcp_tool: None,
        tui_action: Some(AppAction::ToggleDataInspector),
        summary: "Toggle TUI Live Data Inspector bottom dock (simultaneous LE/BE integers, floats, bits, UTF-8, peer diff)",
        human_hint: "Press `i` in TUI to toggle the live LE/BE scalar & UTF-8 inspector dock at the cursor",
        agent_hint: "TUI-only live cursor scalar decoder; agents should call `read_bytes` or `read_context` to decode raw integers/floats",
    },
    CapabilityMeta {
        id: "help",
        cli_command: Some("hexing-unit --agent-help"),
        mcp_tool: None,
        tui_action: Some(AppAction::ShowHelpModal),
        summary: "Show live keybindings in TUI (`?`) or machine-readable agent reference (`--agent-help`)",
        human_hint: "Press `?` inside the TUI for live keybindings or run `hexing-unit --help`",
        agent_hint: "Run `hexing-unit --agent-help` for compact Pure-TOON v4.4 CLI + MCP + plugin schema reference",
    },
];

/// Returns the static canonical capability registry.
pub fn core_capabilities() -> &'static [CapabilityMeta] {
    CORE_CAPABILITIES
}

/// Concise human-friendly footer attached to `hexing-unit --help`.
pub fn render_cli_human_footer() -> String {
    let mut out = String::with_capacity(CLI_FOOTER_INIT_CAP);
    out.push_str("QUICK EXAMPLES:\n");
    out.push_str("  hexing-unit file.bin                              Open interactive TUI viewer\n");
    out.push_str("  hexing-unit dump file.bin -o 0x0 -l 256           Stream hex dump to stdout\n");
    out.push_str("  hexing-unit context file.bin -o 0x100 -B 64 -A 64 Read before/after context around offset\n");
    out.push_str("  hexing-unit search --hex '48 8b ?? 4? c3' -C 16 a Search masked hex + context (0=hit, 1=miss)\n");
    out.push_str("  hexing-unit diff a.bin b.bin                      Stream binary diff (exit 0=equal, 1=diff)\n");
    out.push_str("  hexing-unit derive a.bin -o 0x40 -l 256 -s xor:5a Carve & transform bytes (slice/xor/rot/zlib/gzip/b64)\n");
    out.push_str("  hexing-unit plugins                               List built-in views and loaded plugins\n");
    out.push_str("  hexing-unit config init                           Export editable default config.toml\n");
    out.push_str("  hexing-unit --mcp                                 Start Pure-TOON v4.4 MCP server on stdio\n");
    out.push_str("  hexing-unit --agent-help                          Emit compact TOON reference for AI agents\n");
    out
}

fn write_capabilities_table(w: &mut ToonWriter<'_>) {
    let caps = core_capabilities();
    w.write_table_header(
        "capabilities",
        caps.len(),
        &["id", "cli", "mcp_tool", "summary", "agent_hint"],
    );
    for cap in caps {
        w.push_raw("  ");
        w.write_cell_str(cap.id);
        w.push_char('\t');
        w.write_cell_str(cap.cli_command.unwrap_or("-"));
        w.push_char('\t');
        w.write_cell_str(cap.mcp_tool.unwrap_or("-"));
        w.push_char('\t');
        w.write_cell_str(cap.summary);
        w.push_char('\t');
        w.write_cell_str(cap.agent_hint);
        w.push_char('\n');
    }
}

fn write_plugin_tools_table(w: &mut ToonWriter<'_>, plugin_specs: &[PluginToolSpec]) {
    if plugin_specs.is_empty() {
        w.write_empty_array_field("plugin_tools");
        return;
    }
    w.write_table_header(
        "plugin_tools",
        plugin_specs.len(),
        &["plugin_id", "tool_name", "required_args", "description", "agent_hint"],
    );
    for spec in plugin_specs {
        let req = if spec.required_args.is_empty() {
            "-".to_string()
        } else {
            spec.required_args.join(",")
        };
        let hint = spec
            .agent_hint
            .as_deref()
            .or(spec.human_hint.as_deref())
            .unwrap_or("-");
        w.push_raw("  ");
        w.write_cell_str(&spec.plugin_id);
        w.push_char('\t');
        w.write_cell_str(&spec.tool_name);
        w.push_char('\t');
        w.write_cell_str(&req);
        w.push_char('\t');
        w.write_cell_str(&spec.description);
        w.push_char('\t');
        w.write_cell_str(hint);
        w.push_char('\n');
    }
}

/// Renders the `--agent-help` reference in compact Pure-TOON v4.4 format, including
/// CLI exit-code semantics, core capabilities, and all currently loaded plugin tools.
pub fn render_agent_help(plugin_specs: &[PluginToolSpec]) -> String {
    let mut out = String::with_capacity(AGENT_HELP_INIT_CAP);
    {
        let mut w = ToonWriter::new(&mut out);
        w.write_field_str("format", "toon-v4.4");
        w.write_field_str("binary", "hexing-unit");
        w.write_field_str(
            "exit_codes",
            "0=ok_or_match_or_equal, 1=no_match_or_diff_found, 2=usage_config_or_runtime_error",
        );
        w.write_field_str(
            "size_and_offset_syntax",
            "decimal | 0xHEX | KiB/MiB/GiB/TiB (1024^n) | KB/MB/GB/TB (1000^n) | K/M/G/T/B",
        );
        w.write_field_str(
            "global_flags",
            "--config PATH, --plugin-dir DIR, --no-plugins, --theme PATH, --keymap PATH, --hex-width pow2|auto|N, --max-read-bytes SIZE, --max-memory SIZE, --backing auto|snapshot|mmap|pread, --no-mmap, --preload, --snapshot, --workspace DIR, --allow-outside-workspace, --mcp, --structured-content, --agent-help",
        );
        write_capabilities_table(&mut w);
        write_plugin_tools_table(&mut w, plugin_specs);
    }
    out
}

/// Generates dynamic MCP `initialize.instructions` directly from live workspace root,
/// effective [`McpConfig`] bounds, and all loaded [`PluginToolSpec`] entries.
pub fn render_mcp_instructions(
    workspace_root: &Path,
    mcp_config: &McpConfig,
    plugin_specs: &[PluginToolSpec],
) -> String {
    let mut out = String::with_capacity(MCP_INSTRUCTIONS_INIT_CAP);
    let _ = writeln!(
        out,
        "hexing-unit MCP server (Pure-TOON v4.4, tab-delimited tables, 2-space indentation; workspace: {}).",
        workspace_root.display()
    );
    let _ = writeln!(
        out,
        "Limits: default_read_bytes={}, max_read_bytes={}, max_list_files={}, workspace_max_depth={}, default_viewport={}x{}.",
        mcp_config.default_read_bytes,
        mcp_config.max_read_bytes,
        mcp_config.max_list_files,
        mcp_config.workspace_max_depth,
        mcp_config.default_viewport_rows,
        mcp_config.default_viewport_cols,
    );
    out.push_str(
        "Workflow:\n\
         1. Discover files with `list_workspace_files`, then open with `open_file` (optional `view_id` switches view atomically).\n\
         2. Read exact raw bytes with `read_bytes`, surrounding anchor windows with `read_context` (omitted `offset` uses slot cursor), or formatted panes via `read_viewport` / `slot_info`.\n\
         3. Search with `search` (regex, `literal: true`, `case_insensitive: true`, or `mode: \"hex\"` with masked wildcards `??`/`?`/`4?`/`?5`/`0x4?`/`\\x48\\x??`; optional `context_bytes: 0..=512`; pass `slot_ids` or `scope: \"all_slots\"` for multi-slot search).\n\
         4. Recall prior per-slot queries and resume cursors via `search_history` (or `slot_info` preview).\n\
         5. Carve & transform slices into zero-disk `derived://` slots with `derive_slot` (`slice`, `xor`, `rot`, `rol`, `ror`, `zlib`, `gzip`, `deflate`, `base64`, `hex_decode`, or 1..=8 `steps`); derived slots work natively with views, plugins, `search`, `compare_slots`, and `pin_region`.\n\
         6. Compare two open slots with `compare_slots` and resume via `next_offset_a`/`next_offset_b`; move slots with `navigate_offset`; pin hot slices with `pin_region`/`unpin_region`.\n",
    );
    if !plugin_specs.is_empty() {
        out.push_str("Loaded plugin tools (always visible in tools/list; callable directly via tools/call with optional slot_id/offset/length):\n");
        for spec in plugin_specs {
            let mcp_name = format!(
                "{}__{}",
                sanitize_plugin_id(&spec.plugin_id),
                sanitize_plugin_id(&spec.tool_name)
            );
            let hint = spec
                .agent_hint
                .as_deref()
                .map(|h| format!(" — {}", h))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "- {} [{}]: {}{}",
                mcp_name, spec.plugin_id, spec.description, hint
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capabilities_render_agent_help_and_mcp_instructions() {
        assert!(!core_capabilities().is_empty());
        let footer = render_cli_human_footer();
        assert!(footer.contains("--agent-help"));
        assert!(footer.contains("config init"));
        assert!(footer.contains("context file.bin"));

        let spec = PluginToolSpec {
            plugin_id: "elf_view".to_string(),
            view_id: "elf_view".to_string(),
            tool_name: "inspect_elf".to_string(),
            description: "Decode ELF headers".to_string(),
            human_hint: Some("Use on ELF binaries".to_string()),
            agent_hint: Some("Call at offset 0".to_string()),
            slice_policy: crate::plugin::PluginSlicePolicy::Viewport,
            required_args: vec!["section".to_string()],
            plugin_input_schema: serde_json::json!({"type": "object"}),
            mcp_input_schema: serde_json::json!({"type": "object"}),
        };

        let help = render_agent_help(std::slice::from_ref(&spec));
        assert!(help.contains("format: toon-v4.4"));
        assert!(help.contains("inspect_elf"));
        assert!(help.contains("Call at offset 0"));
        assert!(help.contains("read_context"));
        assert!(help.contains("search_history"));

        let instr = render_mcp_instructions(
            Path::new("/tmp/ws"),
            &McpConfig::default(),
            &[spec],
        );
        assert!(instr.contains("/tmp/ws"));
        assert!(instr.contains("elf_view__inspect_elf"));
        assert!(instr.contains("max_read_bytes="));
        assert!(instr.contains("read_context"));
        assert!(instr.contains("search_history"));
    }
}
