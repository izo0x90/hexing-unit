# Hexing Unit — Full System Capability & Navigation Map

> **Purpose:** Ground-truth inventory of every CLI surface, core engine capability, TUI navigation path, and MCP tool/protocol surface as currently implemented at commit `42a02df`, with exact `file:line` and symbol references.
> This map drives the end-to-end testing brief (`docs/e2e_test_plan_brief.md`) and the subsequent CLI / TUI / MCP fluency polish pass.

---

## 1. Module Architecture Overview

| Layer | File(s) | Core Responsibility |
| --- | --- | --- |
| **CLI Entrypoint** | `src/main.rs` | `Args` parsing (`clap`), backing config & workspace root resolution, launches TUI (`run_tui` / `run_tui_welcome`), MCP (`run_mcp_server`), or CLI stub (`run_cli_stub`). |
| **Config, Theme & Keymap** | `src/config.rs` | Constants, `Config`, `Theme` (Vim `.vim` parser), `AppAction`, `InputMode`, `KeyBindings` (multi-key Vim chords), `ViewKeyBindings`, `PickerConfig`, `MCP_TOON_INSTRUCTIONS`. |
| **OS I/O & Memory** | `src/os_io.rs` | Cross-platform `available_memory_bytes`, `page_size`, `try_resize_zeroed_vec`, `madvise` (`WILLNEED`/`SEQUENTIAL`/`NORMAL`), `posix_fadvise` (`WILLNEED`/`SEQUENTIAL`/`NORMAL`/`DONTNEED`), macOS `F_NOCACHE`/`F_RDAHEAD`/`F_RDADVISE`, `read_at_exact_or_eof`. |
| **3-Mode Backing & Safety** | `src/backing.rs`, `src/buffered_file.rs` | `FileBacking` (`HeapSnapshot` / `Mmap` / `PagedPread` + synthetic `from_memory_bytes`), `BackingConfig`, `ByteRange`, `BackingReadHandle` (lock-free cloneable reader with shared `Mmap -> Pread` revocation), `BufferedFileView`, built-in `HexSymbolTransformer` & `PlainTextTransformer`. |
| **Multi-Slot & Derived Slots** | `src/slots.rs`, `src/slot_derived.rs` | `SlotManager` (up to 32 slots, Focus + Ambient LRU eviction, global RAM budget), `FileSlot`, `PinnedRegion` (`PinId`), `SlotOrigin`, `open_derived_slot` (`derived://s{id}/{slug}`), `is_derived_uri`. |
| **Streaming Search & Diff** | `src/search.rs`, `src/search_stream.rs`, `src/search_stream_pread.rs`, `src/cross_slot.rs`, `src/diff_stream.rs` | `ParsedSearchQuery` (`Auto`/`Text`/`Hex`, smart-case, `\c`/`\C`), range-clamped forward/backward SIMD search (`SearchScratch` + `CarryWindow`), multi-slot resumable search (`stream_search_slots` + per-target `ByteRange`), streaming binary diff (`stream_diff_handles`, 4 KiB / 64 B SIMD skipping, coalesced `DiffRun`, tail reporting). |
| **Headless Engine Facade** | `src/engine.rs`, `src/engine_cross_slot.rs` | `FileEngine` (Focus Slot mirroring, workspace boundary validation, background TUI search thread, `open_derived_slot`, `stream_search_slot_range`, `stream_search_slots`, `compare_slots`, `CompareState`, `jump_diff`). |
| **C-ABI Plugin Host** | `src/abi.rs`, `src/plugin.rs`, `src/transformer.rs` | `FFIPluginVTable`, `NativePlugin` (panic-isolated FFI), `PluginTransformer`, `PluginManager` (scans `./plugins` and `$HOME/.config/hexing_unit/plugins`), `ViewTransformer` trait. |
| **TUI Frontend** | `src/ui.rs`, `src/picker.rs`, `src/welcome.rs`, `src/logo_data.rs` | `UIApp` layer stack (`Welcome`, `View`, `FuzzyFinder`), `HexViewComponent`, `PlainTextViewComponent`, `PluginTuiView`, `MainView`, `PickerComponent` (4 modes: FileSearch, GrepMatches, ViewSwitcher, SlotSwitcher), animated `WelcomeComponent`. |
| **MCP Server & TOON v4.4** | `src/mcp.rs`, `src/mcp_cross_slot.rs`, `src/mcp_schemas.rs`, `src/mcp_transport.rs`, `src/toon.rs` | `McpServer` stdio JSON-RPC 2.0 loop, `ActiveCancelTracker`, live `notifications/progress` & `notifications/cancelled`, 12 core tools + dynamic plugin tools, zero-alloc `ToonWriter` v4.4 encoder. |

---

## 2. CLI Surface (`src/main.rs`)

Binary name declared in `clap`: `hexing_unit` (`src/main.rs:15`).

| Flag / Arg | Short | Type / Values | Default | Code Ref | Current Behavior / Notes |
| --- | --- | --- | --- | --- | --- |
| `[FILE]` | — | `Option<PathBuf>` | `None` | `src/main.rs:18-20` | Opens single file into Focus Slot `s1`; if omitted in TUI mode launches `WelcomeComponent`. *(Cannot pass multiple files to open multiple slots on startup.)* |
| `--buffer-size <SIZE>` | `-b` | `Option<String>` (e.g. `512MB`) | `None` (50% free RAM) | `src/main.rs:22-24, 126-127, 304-313` | Legacy capacity / fallback for `--max-memory`. Overlaps with `--max-memory`. |
| `--backing <MODE>` | — | `auto \| snapshot \| heap \| mmap \| pread` | `auto` | `src/main.rs:26-28, 110-121` | Sets default `BackingMode`. Overridden silently if `--snapshot` is also passed. |
| `--max-memory <SIZE>` | — | `Option<String>` (e.g. `512MB`, `4GB`) | Live 50% avail RAM | `src/main.rs:30-32, 124-125` | Caps auto-backing and `SlotManager` RAM budget; errors on invalid or `0`. Takes precedence over `--buffer-size`. |
| `--no-mmap` | — | `bool` | `false` | `src/main.rs:34-36` | Downgrades `mmap` selections to `pread`. |
| `--preload` | — | `bool` | `false` | `src/main.rs:38-40` | Issues non-blocking OS read-ahead warmup (`MADV_WILLNEED`/`F_RDADVISE`) on mmap open. |
| `--snapshot` | — | `bool` | `false` | `src/main.rs:42-44, 110-111` | Shorthand for `--backing snapshot`; overrides `--backing` without warning. |
| `--cli` | `-c` | `bool` | `false` | `src/main.rs:46-48, 194-198, 336-337` | **STUB**: `run_cli_stub` prints two placeholder lines and exits 0; errors if `FILE` omitted. |
| `--mcp` | `-m` | `bool` | `false` | `src/main.rs:50-52, 200-223` | Runs stdio JSON-RPC MCP server (`McpServer::run_stdio`). Works with or without `[FILE]`. |
| `--structured-content` | — | `bool` | `false` | `src/main.rs:54-56, 218` | Enables JSON `structuredContent` alongside TOON v4.4 text when client negotiates `protocolVersion >= "2025-06-18"`. |
| `--workspace <DIR>` | — | `Option<PathBuf>` | `cwd` (or parent of outside `[FILE]`) | `src/main.rs:58-60, 166-192` | Anchors workspace boundary enforcement and fuzzy file picker root. |
| `--allow-outside-workspace` | — | `bool` | `false` | `src/main.rs:62-64` | Disables workspace canonical-path boundary checks. |
| `--picker-min-width <WIDTH>` | — | `Option<u16>` | `110` | `src/main.rs:66-68, 284-286` | Minimum popup width to show picker preview pane. |
| `--picker-ignore <PATTERNS>` | — | `Vec<String>` (comma-delimited) | `[]` | `src/main.rs:70-72, 287-289` | Ignore patterns for fuzzy file picker (`fff_search`). |
| `--no-gitignore` | — | `bool` | `false` | `src/main.rs:74-76, 290-292` | Disables `.gitignore` filtering in fuzzy file picker. |
| `--match-limit <LIMIT>` | — | `Option<usize>` | `100` | `src/main.rs:78-80, 293-295` | Max search matches per TUI background search chunk. |
| `--search-chunk-size <SIZE>` | — | `Option<String>` | `4MB` | `src/main.rs:82-84, 296-300` | Chunk size for TUI search; **silently ignores** invalid strings instead of returning an error. |

### Implicit / Hardcoded Configuration Paths (No CLI Flags Yet)
- **Theme file:** Hardcoded `DEFAULT_THEME_PATH = "./assets/shades_of_purple.vim"` (`src/config.rs:88`, loaded in `src/main.rs:283`); falls back silently to `Config::default()` if run from outside the repo root.
- **Custom keymap file:** `KeyBindings::from_file` (`src/config.rs:613-647`) parses Vim-style `nmap`/`imap`/`map` lines, **but is never invoked from `Config::load` or `src/main.rs`**.
- **Plugin directories:** `PluginManager::scan_plugins` (`src/plugin.rs:472-481`) scans `./plugins` and `$HOME/.config/hexing_unit/plugins` only (no `--plugin-dir` CLI flag).

---

## 3. Core Engine Capabilities (`src/backing.rs`, `src/slots.rs`, `src/slot_derived.rs`, `src/engine*.rs`)

| Capability | API / Entrypoint | Key Semantics & Limits | Code Ref |
| --- | --- | --- | --- |
| **3-Mode Auto Backing** | `FileBacking::open_with_resolved_config` | `HeapSnapshot` (`<= 256 MiB` & fits budget), `Mmap` (larger files fitting memory budget unless `--no-mmap`), `PagedPread` (multi-GB / unbounded fallback, 1 MiB sliding viewport window + `POSIX_FADV_DONTNEED` / `F_NOCACHE`). | `src/backing.rs`, `src/config.rs:133-139` |
| **SIGBUS-Safe Freshness Guard** | `FileBacking::check_freshness`, `BackingReadHandle::guard_before_read` | Live `fstat()` compares `(len, mtime, dev, ino)`. Truncation, modification, or `fstat` error sets `stale = true`, sets shared `revoked` atomic, and downgrades `Mmap -> Pread` in place. | `src/backing.rs:318-353, 813-887` |
| **Multi-Slot Management** | `SlotManager` (`open_slot`, `focus_slot`, `cycle_focus`, `close_slot`, `ordered_slot_ids`) | Up to `DEFAULT_MAX_OPEN_SLOTS = 32` slots (`s1`, `s2`, ...). One Focus Slot + N Ambient Slots. LRU evicts Ambient slots under RAM/slot pressure while protecting Focus. Re-opening canonical disk path reuses existing slot & cursor. | `src/slots.rs:425-950` |
| **Private-RAM Pinned Slices** | `SlotManager::pin_region`, `unpin_region` | Copies `[offset, offset+len)` into private `Arc<Vec<u8>>` (`PinId` `p1`, `p2`, ...). Max `1024` pins/slot, label `<= 1024 B`, counted against global RAM cap, tracks fingerprint staleness. | `src/slots.rs:995-1095` |
| **Derived / Virtual Slots (Lego Stud 2/4)** | `FileBacking::from_memory_bytes`, `SlotManager::open_derived_slot`, `FileEngine::open_derived_slot` | Registers in-memory `Arc<Vec<u8>>` as first-class slot with URI `derived://s{id}/{slug}` and `SlotOrigin { source_slot, source_range, producer }`. Synthetic (`is_synthetic() == true`, zero disk syscalls, always Fresh). Label/producer `<= 128 B`. | `src/backing.rs`, `src/slot_derived.rs:1-155`, `src/engine_cross_slot.rs:21-50` |
| **Range-Clamped Streaming Search (Lego Stud 1)** | `stream_search_range`, `stream_search_compiled_range`, `FileEngine::stream_search_slot_range` | Forward & backward SIMD `regex::bytes` search over `Heap`/`Mmap`/`PagedPread` with optional `range_bound`, reusable `SearchScratch`, `CarryWindow` overlap, `(max_matches, max_scan_bytes, timeout_ms)` budget, live `cancel_token` & `on_progress`. | `src/search_stream.rs`, `src/search_stream_pread.rs`, `src/engine_cross_slot.rs:79-119` |
| **Cross-Slot Resumable Search (Lego Stud 3)** | `stream_search_slots`, `FileEngine::stream_search_slots` | Compiles regex once, reuses one `SearchScratch` across `FocusSlot` / `ExplicitSlots(<= 64)` / `AllSlots` (ascending `SlotId`). Supports per-target `CrossSlotTarget.range: Option<ByteRange>`, global budget without `0 == unlimited` wraparound, monotonic progress, focus-invariant. | `src/cross_slot.rs:1-376`, `src/engine_cross_slot.rs:198-262` |
| **Core Streaming Binary Diff (Lego Stud 3)** | `stream_diff_handles`, `FileEngine::compare_slots`, `FileEngine::jump_diff` | Streaming bytewise diff across any two slots (or two offsets of same slot). O(1) self-equality short-circuit, 4 KiB + 64 B SIMD skipping, coalesced `DiffRun` + hex preview (`<= 64 B`), `tail_a_bytes`/`tail_b_bytes`, `open_run_split`, exact `remaining_len_a/b`, bounded same-file page-cache eviction, `CompareState` auto-invalidated on close/eviction/stale. | `src/diff_stream.rs:1-703`, `src/engine.rs:23-38, 180-198`, `src/engine_cross_slot.rs:265-376` |
| **View Transformers & C-ABI Plugins** | `ViewTransformer`, `PluginManager`, `NativePlugin` | Built-in `core.hex_symbol` (3 panes: Address, Hex, Symbol) and `core.plain_text` (2 panes: Line Num, Content). Dynamic `.so`/`.dylib`/`.dll` loaded via `FFIPluginVTable` with panic isolation & custom MCP tool schema validation. | `src/transformer.rs`, `src/buffered_file.rs`, `src/plugin.rs`, `src/abi.rs` |
| **Pure TOON v4.4 Encoder** | `ToonWriter`, `encode_hex_lower` | Zero-allocation tab-delimited TOON v4.4 formatting (`key[N\t]{col1\tcol2}:`) for viewports, search matches, diff runs, and slot metadata. | `src/toon.rs` |

---

## 4. TUI Navigation Map (`src/config.rs`, `src/ui.rs`, `src/picker.rs`, `src/welcome.rs`)

### 4.1 Layer Stack & Modal Modes
1. **`AppLayer::Welcome(WelcomeComponent)`** (`src/welcome.rs:431`) — Shown when started without `[FILE]`. Animated ASCII water-drop logo + bottom badge showing **only `[q] Exit Viewer`** (`src/welcome.rs:547-566`). Does not consume any keys itself; global unconsumed actions (`Ctrl+p` file finder, `q` quit, etc.) fall through from `UIApp`.
2. **`AppLayer::View(LayerView)`** (`src/ui.rs:737`) — Active file viewer (`HexViewComponent`, `PlainTextViewComponent`, or `PluginTuiView`), rendered by `MainView` (`src/ui.rs:1920-2015`):
   - **Header (1 row):** Centered file path (`MainView::render`, `src/ui.rs:1998-2004`).
   - **Data Area:** Multi-pane bordered layout (`render_transformer_panes`, `src/ui.rs:250-292`).
   - **Footer (1 row):** Left badge `EXIT VIEWER` + `[sN/M] <q> │ Search: ...`, right `[BACKING][NP][STALE] │ View: 0x...-0x... │ RAM: ... │ Size (%)` (`src/ui.rs:1921-1993`).
   - **Footer Prompt States (`FooterState`):** `Normal`, `SearchPrompt` (`/`), `BackgroundSearch` (`[SEARCHING...]`), `LoadingBlock` (`[LOADING BLOCK...]`), `CancelSearchPrompt` (`Y/N` guard when navigating away during active search).
3. **`AppLayer::FuzzyFinder(Box<PickerComponent>)`** (`src/picker.rs`) — Overlay popup (`85% x 80%`) with 4 modes:
   - `PickerMode::FileSearch` (`Ctrl+p`) — Live workspace fuzzy finder (`fff_search`) + right preview pane (when popup width `>= 110`).
   - `PickerMode::GrepMatches` (`g/`) — Search matches list with `Load Previous` / `Load Next` sentinels + context preview (derived-slot safe).
   - `PickerMode::ViewSwitcher` (`v`) — Built-in + loaded C-ABI plugin views with metadata preview.
   - `PickerMode::SlotSwitcher` (`gs`) — Open Focus/Ambient/Derived slots with `SlotOrigin` provenance preview for derived slots.

### 4.2 Complete Keybinding & Mouse Dispatch Table

#### Normal Mode (`InputMode::Normal`, `src/config.rs:545-589`)
| Key / Chord | `AppAction` | Signal / Handler | Code Ref | Notes |
| --- | --- | --- | --- | --- |
| `h` / `←` | `MoveCursorLeft` | Local cursor or `RequestSlide(-1, -1)` | `src/ui.rs:495-507, 634-646` | Works in Hex & PlainText; **unhandled in `PluginTuiView`** (`src/ui.rs:399-410`). |
| `l` / `→` | `MoveCursorRight` | Local cursor or `RequestSlide(1, 1)` | `src/ui.rs:508-520, 647-659` | Same (`PluginTuiView` missing nav). |
| `k` / `↑` / WheelUp | `MoveCursorUp` | Local cursor or `RequestSlide(-1, -cols)` | `src/ui.rs:521-528, 1839-1860` | Mouse wheel calls `execute_pending_signal` directly. |
| `j` / `↓` / WheelDown | `MoveCursorDown` | Local cursor or `RequestSlide(1, cols)` | `src/ui.rs:529-536, 1839-1860` | Same. |
| `Ctrl+d` | `ScrollDownPage` | `slide_down_page(rows, cols)` | `src/ui.rs:546-548` | Description says "Half Page", actual slide is full `rows * cols` page. |
| `Ctrl+u` | `ScrollUpPage` | `slide_up_page(rows, cols)` | `src/ui.rs:550-552` | Same (full `rows * cols` page). |
| `gg` | `ScrollToTop` | `JumpToOffset(0)` | `src/ui.rs:554-556` | Multi-key chord (`key_timeout`). |
| `G` | `ScrollToBottom` | `JumpToOffset(u64::MAX)` (clamped to EOF) | `src/ui.rs:558-560` | Jumps to EOF. |
| `gb` | `JumpToBufferTop` | `JumpToBufferTop` | `src/ui.rs:562-564` | Top of active loaded buffer window. |
| `gB` | `JumpToBufferBottom` | `JumpToBufferBottom` | `src/ui.rs:566-568` | Bottom of active loaded buffer window. |
| `/` | `Search` | Enters `FooterState::SearchPrompt` (`Insert` mode) | `src/ui.rs:1585-1590` | Supports regex, smart-case, `\c` (insensitive), `\C` (sensitive), space-hex (`de ad`), `\xNN` (`src/search.rs:180-226`). |
| `n` | `NextMatch` | Next match / auto-loads next batch if `has_more_forward` | `src/ui.rs:1494-1534` | Wraps to 0 when no more forward matches. |
| `N` | `PrevMatch` | Prev match / auto-loads prev batch if `has_more_backward` | `src/ui.rs:1494-1534` | Wraps to end when no more backward matches. |
| `g/` | `ToggleMatchesPicker` | Opens `PickerComponent::new_grep_matches` | `src/ui.rs:1564-1573` | Shows current Focus Slot matches. |
| `Ctrl+c` | `CancelSearch` | Cancels bg search & clears highlights | `src/ui.rs:1591-1598` | Also cancels prompt / cancel-warning. |
| `Ctrl+p` | `ToggleFuzzyFinder` | Opens/closes `PickerMode::FileSearch` | `src/ui.rs:1553-1563` | Workspace-bounded file opener. |
| `v` | `ToggleViewMode` | Opens `PickerMode::ViewSwitcher` | `src/ui.rs:1103-1125` | Lists built-in + loaded plugin views. |
| `]s` | `NextSlot` | `AppSignal::CycleSlot(true)` | `src/ui.rs:1600, 1159-1178` | Cycles focus forward across open slots. |
| `[s` | `PrevSlot` | `AppSignal::CycleSlot(false)` | `src/ui.rs:1601, 1159-1178` | Cycles focus backward across open slots. |
| `gs` | `ToggleSlotSwitcher` | Opens `PickerMode::SlotSwitcher` | `src/ui.rs:1574-1584` | Lists all open Focus/Ambient/Derived slots. |
| `gx` | `CloseSlot` | `AppSignal::CloseActiveSlot` | `src/ui.rs:1602, 1159-1178` | Closes Focus Slot & promotes MRU slot (or returns to Welcome if none left). |
| `Esc` | `DismissFinder` | Pops picker / dismisses prompt | `src/config.rs:584` | — |
| `q` | `Quit` | Cancels search & sets `self.exit = true` | `src/ui.rs:1673-1677` | Handled globally in `dispatch_action`. |

#### Insert Mode (`InputMode::Insert` — Search Prompt & Picker Modals, `src/config.rs:593-604`)
| Key | `AppAction` | Behavior in Search Prompt / Picker |
| --- | --- | --- |
| Printable chars | `TypeChar(c)` | Appends to `search_input` or picker fuzzy filter query. |
| `Backspace` | `Backspace` | Deletes last character. |
| `Enter` | `ConfirmSelection` | Submits search (`StartSearch`) or confirms selected picker item (`LoadFile` / `LoadFileAtOffset` / `JumpToOffset` / `JumpToSlotOffset` / `SelectView` / `FocusSlot`). |
| `Esc` | `DismissFinder` | Closes prompt / pops picker layer back to `Normal`. |
| `Ctrl+c` | `CancelSearch` | Closes prompt / pops picker layer. |
| `Ctrl+n` / `↓` | `MoveCursorDown` | Next picker item (wraps). |
| `Ctrl+p` / `↑` | `MoveCursorUp` | Previous picker item (wraps). |

#### Built but NOT Yet Wired to TUI Keybindings (Track 3 Studs)
- **`PickerComponent::new_cross_slot_matches`** (`src/picker.rs:257`) + **`AppSignal::JumpToSlotOffset`** (`src/ui.rs:94, 1195-1219`): Tested end-to-end in `tests/picker_tests.rs`, no TUI trigger key/prompt yet.
- **`FileEngine::compare_slots` / `CompareState` / `jump_diff`** (`src/engine_cross_slot.rs:297-376`): No TUI diff trigger, status indicator, or `]d`/`[d` next/prev diff keybindings yet.
- **`SlotManager::pin_region` / `unpin_region`**: Badge `[NP]` renders in footer (`src/ui.rs:1947`), but no TUI keybinding to create/list/remove pins.
- **Go-to-offset prompt (`:0x...` / `Ctrl+g`)** and **Help overlay (`?`)**: Not implemented yet.

---

## 5. MCP Protocol & Tool Surface (`src/mcp.rs`, `src/mcp_cross_slot.rs`, `src/mcp_schemas.rs`)

### 5.1 JSON-RPC 2.0 Lifecycle & Transport (`src/mcp.rs:355-550`, `src/mcp_transport.rs`)
- **Transport:** Line-delimited JSON-RPC 2.0 over `stdin`/`stdout` with dedicated reader thread (`spawn_stdio_reader`, bounded channel `MAX_MCP_CHANNEL_CAPACITY = 64`, max line `4 MiB`, UTF-8 lossy recovery, BrokenPipe clean exit).
- **Methods:**
  - `initialize` → negotiates `protocolVersion` (`2024-11-05` default; `2025-06-18` unlocks optional `structuredContent` when `--structured-content` is enabled), returns `capabilities.tools.listChanged = true`, `serverInfo`, and `instructions` (`MCP_TOON_INSTRUCTIONS`, `src/config.rs:144`).
  - `ping` → `{}`.
  - `tools/list` → 12 core host tools + any active view/plugin dynamic tools.
  - `tools/call` → dispatches with `_meta.progressToken` (throttled `100 ms`, capped at `64` buffered notifications) and live `ActiveCancelTracker`.
  - `notifications/cancelled` (notification, no `id`) → flips `AtomicBool` cancel token for in-flight `requestId` (with bounded pending-cancel buffer for early cancels).
  - `notifications/tools/list_changed` → emitted by `set_view_mode` when switching between views with different tool schemas.

### 5.2 Complete MCP Core Tool Inventory (12 Core Tools + Dynamic Plugin Tools)

| # | Tool Name | Required Args | Optional Args | Code Ref (Schema / Handler) | Output Format (TOON v4.4 / `structuredContent`) |
| --- | --- | --- | --- | --- | --- |
| 1 | `open_file` | `path` | `offset`, `backing` (`auto\|snapshot\|heap\|mmap\|pread`), `preload`, `focus` (default `true`) | `mcp_schemas.rs:283` / `mcp.rs:670` | `slot_id`, `reused`, `focused`, `backing`, `file_size`, `cursor_offset`, `file_path`, `active_view`, `stale`, `evicted_slots`, `engine_status` |
| 2 | `file_info` | — | `slot_id` | `mcp_schemas.rs:297` / `mcp.rs:718` | `file_open`, `slot_id`, `focused`, `backing`, `stale`, `is_derived`, `origin` (if derived), `ram_bytes`, `pinned_bytes`, `pins`, `file_path`, `workspace_root`, `file_size`, `active_view`, `cursor_offset`, `viewport_start`, `viewport_end`, `buffer_capacity`, `status` |
| 3 | `list_slots` | — | — | `mcp_schemas.rs:367` / `mcp.rs:796` | `focus_slot_id`, `slot_count`, `max_open_slots`, `ram_bytes`, `max_memory_bytes`, `slots[N\t]{...}` (includes `is_derived`) |
| 4 | `close_slot` | — | `slot_id` | `mcp_schemas.rs:372` / `mcp.rs:815` | `closed_slot_id`, `new_focus_slot_id`, `remaining_slots`, `ram_bytes` |
| 5 | `read_viewport` | — | `slot_id`, `cols` (`1..=1024`), `rows` (`1..=1024`; `cols*rows <= 256 KiB`) | `mcp_schemas.rs:226` / `mcp.rs:602` | Pure TOON v4.4 viewport table (`hex_symbol`, `plain_text`, or active plugin view) |
| 6 | `navigate_offset` | `offset` | `slot_id`, `cols`, `rows`, `include_viewport` | `mcp_schemas.rs:256` / `mcp.rs:755` | `slot_id`, `requested_offset`, `cursor_offset`, `file_size`, `stale` (+ indented `viewport:` TOON block when `include_viewport: true`) |
| 7 | `list_available_views` | — | — | `mcp_schemas.rs:238` / `mcp.rs:609` | `active_view`, `views[N\t]{id\tname\tdescription\tis_builtin}` |
| 8 | `set_view_mode` | `view_id` | `slot_id` | `mcp_schemas.rs:244` / `mcp.rs:624` | `slot_id`, `active_view`, `previous_view`; may emit `notifications/tools/list_changed` |
| 9 | `pin_region` | `offset`, `len` (`>= 1`) | `slot_id`, `label` (`<= 1024 B`) | `mcp_schemas.rs:380` / `mcp.rs:836` | `slot_id`, `pin_id`, `offset`, `len`, `label`, `stale`, `slot_pinned_bytes`, `total_ram_bytes` |
| 10 | `unpin_region` | — | `slot_id`, `pin_id` | `mcp_schemas.rs:394` / `mcp.rs:879` | `slot_id`, `unpinned_count`, `freed_bytes`, `total_ram_bytes` |
| 11 | `search` | `query`, `mode` (`text\|hex`) | `scope` (`slot\|slots\|all_slots`), `slot_id`, `slot_ids` (`1..=64`), `resume_slot_id`, `start_offset`, `end_offset`, `direction` (`forward\|backward`), `max_matches` (`1..=50`, default `20`), `max_scan_bytes` (default `256 MiB`, `0`=unlimited), `timeout_ms` (default `5000`, `0`=unlimited) | `mcp_schemas.rs:304` / `mcp_cross_slot.rs:190` | Single-slot: `slot_id`, `query`, `mode`, `direction`, `stop_reason`, `done`, `bytes_scanned`, `scanned_from`, `scanned_to`, `next_offset`, `match_count`, `matches[N\t]{offset\tlength\tend}`. Multi-slot: `scope`, `slots_scanned`, `slots_completed`, `slots_remaining`, `next_slot_id`, `next_offset`, `matches[N\t]{slot_id\toffset\tlength\tend}` |
| 12 | `compare_slots` | `slot_a`, `slot_b` | `offset_a`, `offset_b`, `len_a`, `len_b`, `max_diffs` (`1..=200`, default `50`), `max_scan_bytes` (default `64 MiB`), `timeout_ms` (default `5000`), `preview_bytes` (`0..=64`, default `32`) | `mcp_schemas.rs:342` / `mcp_cross_slot.rs:212` | `slot_a`, `slot_b`, `equal`, `done`, `stop_reason`, `open_run_split`, `bytes_compared`, `start_offset_a/b`, `next_offset_a/b`, `remaining_len_a/b`, `tail_a_bytes`, `tail_b_bytes`, `file_size_a/b`, `diff_count`, `diffs[N\t]{offset_a\toffset_b\tlength\thex_a\thex_b}` |
| 13+ | *(Dynamic plugin tools)* | Defined by plugin manifest | Defined by plugin manifest | `mcp.rs:312-324, 932-955` | Plugin JSON auto-encoded to TOON v4.4 (plus optional `structuredContent`). |

---

## 6. Symmetry Matrix & Initial Native Fluency Observations

| Capability | CLI | TUI (Human) | MCP (Agent) | Gap / Fluency Note |
| --- | --- | --- | --- | --- |
| Discover workspace files | — | `Ctrl+p` fuzzy finder | **Missing** | Agents cannot discover files in workspace without an external shell/fs tool. |
| Open single / multiple files | Single `[FILE]` only | `Ctrl+p` opens into slot | `open_file` (with `focus: false`) | CLI should accept multiple `[FILES]...` to pre-load slots; TUI lacks "open in background slot" or backing picker. |
| View switching & plugins | Auto-scan `./plugins` | `v` switcher (`PluginTuiView` lacks cursor nav!) | `list_available_views`, `set_view_mode` | `PluginTuiView` needs cursor/scroll parity; CLI lacks `--plugin-dir`. |
| Jump to exact offset | — | **Missing** (`gg`/`G`/`gb`/`gB` only) | `navigate_offset` | Humans expect `:0x1000` or `Ctrl+g` goto-offset in a hex viewer. |
| Single-slot search | `--match-limit`, `--search-chunk-size` | `/`, `n`, `N`, `g/`, `Ctrl+c` | `search` (scope=`slot`, `end_offset`) | TUI doesn't expose range-clamped search or explicit text-vs-hex indicator in prompt. |
| Cross-slot search | — | **Unwired** (`new_cross_slot_matches` exists) | `search` (`slots` / `all_slots`) | Needs TUI keybinding (e.g. `gS` or search prompt toggle) + picker wiring. |
| Binary diff (`compare_slots`) | — | **Unwired** (`CompareState` + `jump_diff` exist) | `compare_slots` | Needs TUI diff picker / `]d` `[d` navigation + diff status indicator. |
| Pin regions | — | Footer `[NP]` badge only (unwired) | `pin_region`, `unpin_region` | Needs TUI pin/unpin/list modal. |
| Discoverability / Self-teaching | `--help` (mixed legacy/new flags, `--cli` stub) | Welcome only shows `[q] Exit Viewer`; footer emphasizes `EXIT VIEWER`; **no `?` help overlay** | `MCP_TOON_INSTRUCTIONS` only explains TOON syntax (no workflow/pagination hints) | Biggest leverage point for both human and agent "feels like I've used it for years" fluency. |
| Idle performance | — | `UIApp::run` redraws ~166 FPS while idle (`src/ui.rs:1336`) | Idle blocks cleanly on `stdin` channel | Gate TUI redraws on `is_dirty || anim_tick` during UI overhaul. |
