use crate::buffered_file::ByteCategory;
pub mod fuzzy_score_consts {
    pub const BASE: u32 = 100;
    pub const BOUNDARY_BONUS: u32 = 20;
    pub const CONSECUTIVE_BONUS: u32 = 15;
    pub const EARLY_MATCH_MAX_BONUS: u32 = 20;
}
pub mod layout_consts {
    pub const WORST_CASE_CHARS_PER_ROW_MULT: usize = 4;
    pub const CHARS_PER_HEX_BYTE: u16 = 2;
    pub const BORDER_CHARS_COUNT: u16 = 2;

    pub const ADDRESS_SEPARATOR_WIDTH_CHAR: u16 = 1;
    pub const ADDRESS_SECTION_WIDTH_CHAR: u16 = 16;
    pub const ADDRESS_SECTION_COUNT: u16 = 2;
    pub const ADDRESS_WIDTH_CHAR: u16 =
        (ADDRESS_SECTION_WIDTH_CHAR * ADDRESS_SECTION_COUNT)
            + ADDRESS_SEPARATOR_WIDTH_CHAR * (ADDRESS_SECTION_COUNT - 1)
            + BORDER_CHARS_COUNT;

    pub const ADDRESS_WIDE_BREAKPOINT: usize = 80;
    pub const ADDRESS_MEDIUM_BREAKPOINT: usize = 54;
    pub const ADDRESS_INNER_RANGE64: usize = 33;
    pub const ADDRESS_INNER_SINGLE64: usize = 16;
    pub const ADDRESS_INNER_SINGLE32: usize = 8;
    pub const ADDRESS_BORDER_OVERHEAD: usize = 2;
    pub const HEX_MIN_BYTES_CLAMP: usize = 1;

    pub const HEX_VIEW_SEPARATOR_WIDTH_CHAR: u16 = 1;
    pub const HEX_VIEW_SECTION_WIDTH_BYTES: u16 = 2;
    pub const HEX_VIEW_SECTION_WIDTH_CHAR: u16 = HEX_VIEW_SECTION_WIDTH_BYTES * CHARS_PER_HEX_BYTE;

    // View margins & overhead heights
    pub const UI_HEADER_HEIGHT: u16 = 1;
    pub const UI_FOOTER_HEIGHT: u16 = 1;
    pub const BLOCK_VERTICAL_OVERHEAD: u16 = 2; // Border top + bottom lines
    pub const BLOCK_HORIZONTAL_OVERHEAD: u16 = 2; // Border left + right columns

    // Hex view formatting
    pub const HEX_SECTION_SEPARATOR: &str = "-";

    pub const GRID_DIVISION_FACTOR: u16 = 3;
    pub const HEX_COL_WIDTH_FACTOR: u16 = 2;
    pub const BYTES_PER_CHAR_FACTOR: u16 = 2;
    pub const HEADER_HEIGHT_LINES: u16 = 1;
    pub const FOOTER_HEIGHT_LINES: u16 = 1;
    pub const FIRST_MATCH_INDEX: usize = 1;

    pub const HEX_BYTE_STR_STRIDE: usize = 2;
    pub const PLAIN_TEXT_LINE_NUM_WIDTH: usize = 8;
    pub const LARGE_LAYOUT_BREAKPOINT: u16 = 95;
    pub const MEDIUM_LAYOUT_BREAKPOINT: u16 = 65;

    /// The absolute minimum number of file bytes displayed per line.
    /// Prevents layout collapse and division-by-zero on ultra-narrow terminal screens.
    pub const MIN_BYTES_PER_LINE: usize = 8;

    pub const SYMBOL_CHARS_PER_BYTE: u16 = 1;
    pub const SAMPLE_RECT_DIMENSION: u16 = 100;
    pub const MAX_CANDIDATE_BYTES_PER_LINE: usize = 1024;
    pub const PREVIEW_ADDRESS_WIDTH: u16 = 16;
    pub const PREVIEW_STRIDE_PER_BYTE: u16 = 4;
    pub const PREVIEW_HEX_OFFSET_X: u16 = 18;
    pub const PREVIEW_SEP1_WIDTH: u16 = 2;
    pub const PREVIEW_SEP2_WIDTH: u16 = 2;
    pub const FINDER_PREVIEW_COLUMN_DIVISOR: usize = 4;
    pub const FINDER_PREVIEW_SEPARATOR_STRIDE: u16 = 3;

    pub const MULTI_KEY_TIMEOUT_MS: u64 = 500;
    pub const ANIMATION_TICK_RATE_MS: u64 = 30;
    pub const IDLE_LOOP_SLEEP_MS: u64 = 1;
    pub const EVENT_POLL_TIMEOUT_MS: u64 = 5;

    pub const DEFAULT_LAYOUT_COLS: usize = 16;
    pub const DEFAULT_LAYOUT_ROWS: usize = 24;
    pub const DRAW_ROWS_PADDING: usize = 4;
    pub const UTF8_ENCODE_BUFFER_LEN: usize = 4;

    // Stage 7 TUI overlay & interactive fluency constants
    pub const HELP_MODAL_WIDTH_PCT: u16 = 80;
    pub const HELP_MODAL_HEIGHT_PCT: u16 = 80;
    pub const GOTO_MODAL_WIDTH_PCT: u16 = 56;
    pub const GOTO_MODAL_HEIGHT_LINES: u16 = 5;
    pub const WHICH_KEY_BAR_HEIGHT: u16 = 2;
    pub const SEARCH_POLL_MS: u64 = 30;
    pub const DEFAULT_TUI_PIN_LENGTH: usize = 4096;
    pub const TUI_DIFF_MAX_RUNS: usize = 256;
    pub const TUI_CROSS_SLOT_MAX_MATCHES: usize = 200;
    pub const PERCENT_SCALE_U64: u64 = 100;
    pub const HELP_KEY_COL_WIDTH: usize = 12;
    pub const CENTER_HALF_DIVISOR: u16 = 2;
    pub const WHICH_KEY_MAX_CONTENT_ROWS: u16 = 5;
    pub const HELP_MODAL_PAGE_STEP: u16 = 8;
}
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::{Color, Style};
use std::borrow::Cow;
use std::collections::HashMap;

use std::path::Path;

pub const HEX_RADIX: u32 = 16;
pub const HEX_NIBBLE_SHIFT: u8 = 4;
pub const HEX_NIBBLE_MASK: u8 = 0x0F;
pub const SEARCH_PREVIEW_PADDING: usize = 60;

pub const BYTES_PER_KB: u64 = 1024;
pub const BYTES_PER_MB: u64 = BYTES_PER_KB * BYTES_PER_KB;
pub const BYTES_PER_GB: u64 = BYTES_PER_MB * BYTES_PER_KB;
pub const BYTES_PER_TB: u64 = BYTES_PER_GB * BYTES_PER_KB;

pub const DEFAULT_FREE_MEM_PERCENTAGE: f64 = DEFAULT_MMAP_RAM_FRACTION;
pub const FALLBACK_FREE_MEM_LIMIT: u64 = DEFAULT_MAX_MEMORY_FALLBACK;
pub const MIN_SENSIBLE_BUFFER_SIZE: u64 = BYTES_PER_MB;
pub const DEFAULT_LINE_LEN: usize = 140;
pub const FALLBACK_TERMINAL_WIDTH: u16 = 80;
pub const FALLBACK_TERMINAL_HEIGHT: u16 = 24;
pub const DEFAULT_THEME_PATH: &str = "./assets/shades_of_purple.vim";
pub const DEFAULT_MCP_COLS: usize = 64;
pub const DEFAULT_MCP_ROWS: usize = 64;
pub const MAX_MCP_COLS: usize = 1024;
pub const MAX_MCP_ROWS: usize = 1024;
pub const MAX_MCP_VIEWPORT_BYTES: usize = 256 * BYTES_PER_KB as usize;
pub const DEFAULT_MCP_READ_BYTES: usize = 4 * BYTES_PER_KB as usize;
pub const DEFAULT_MCP_MAX_READ_BYTES: usize = 64 * BYTES_PER_KB as usize;
pub const HARD_MAX_MCP_READ_BYTES: usize = 16 * BYTES_PER_MB as usize;
pub const DEFAULT_WORKSPACE_MAX_ENTRIES: usize = 10_000;
pub const HARD_MAX_WORKSPACE_ENTRIES: usize = 100_000;
pub const DEFAULT_WORKSPACE_MAX_DEPTH: usize = 16;
pub const HARD_MAX_WORKSPACE_DEPTH: usize = 64;
pub const DEFAULT_MCP_LIST_FILES: usize = 200;
pub const HARD_MAX_HEX_WIDTH: usize = 256;
pub const CLI_STREAM_CHUNK_BYTES: usize = 64 * BYTES_PER_KB as usize;
pub const DEFAULT_CLI_PLUGIN_SLICE_BYTES: usize = BYTES_PER_MB as usize;
pub const CLI_BATCH_LIMIT: usize = 4096;
pub const CLI_OUTPUT_INIT_CAP: usize = 512;
pub const CLI_HEADER_INIT_CAP: usize = 256;
pub const CLI_FOOTER_INIT_CAP: usize = 768;
pub const AGENT_HELP_INIT_CAP: usize = 2048;
pub const MCP_INSTRUCTIONS_INIT_CAP: usize = 1536;
pub const CLI_ROW_ESTIMATE_BYTES: usize = 64;
pub const CLI_ADDR_HEX_DIGITS_32: usize = 8;
pub const CLI_ADDR_HEX_DIGITS_64: usize = 16;
pub const CLI_HEX_CELL_STRIDE: usize = 3;
pub const CLI_TOON_ROW_MULT: usize = 4;
pub const CLI_TOON_ROW_OVERHEAD: usize = 32;
pub const CLI_ASCII_PRINTABLE_MIN: u8 = 0x20;
pub const CLI_ASCII_PRINTABLE_MAX: u8 = 0x7e;
pub const WORKSPACE_BINARY_SNIFF_BYTES: usize = 512;
pub const ASCII_TAB: u8 = 0x09;
pub const ASCII_LF: u8 = 0x0a;
pub const ASCII_CR: u8 = 0x0d;
pub const WORKSPACE_BINARY_CONTROL_DIVISOR: usize = 3;
pub const MAX_MCP_LINE_BYTES: usize = 4 * BYTES_PER_MB as usize;
pub const MAX_MCP_CHANNEL_CAPACITY: usize = 64;
pub const MAX_MCP_REQUEST_ID_STR_LEN: usize = 256;
pub const DEFAULT_MCP_PROGRESS_INTERVAL_MS: u64 = 100;
pub const MAX_MCP_BUFFERED_PROGRESS: usize = 64;
pub const MAX_PIN_LABEL_BYTES: usize = 1024;
pub const MAX_PINS_PER_SLOT: usize = 1024;
pub const MAX_SEARCH_PREVIEW_MATCH_BYTES: usize = 128;
pub const SEARCH_CANCEL_CHECK_MASK: usize = 0x0FFF;
pub const DEFAULT_MCP_SEARCH_MAX_MATCHES: usize = 20;
pub const MAX_MCP_SEARCH_MATCHES: usize = 50;
pub const DEFAULT_MCP_SEARCH_MAX_SCAN_BYTES: u64 = 256 * BYTES_PER_MB;
pub const DEFAULT_MCP_SEARCH_TIMEOUT_MS: u64 = 5000;
pub const DEFAULT_MCP_MAX_PENDING_CANCELS: usize = 64;

pub const DEFAULT_DIFF_CHUNK_BYTES: usize = 2 * BYTES_PER_MB as usize;
pub const MAX_STREAM_CHUNK_BYTES: usize = 64 * BYTES_PER_MB as usize;
pub const DEFAULT_DIFF_PREVIEW_BYTES: usize = 32;
pub const MAX_DIFF_PREVIEW_BYTES: usize = 64;
pub const DEFAULT_MCP_DIFF_MAX_RUNS: usize = 50;
pub const MAX_MCP_DIFF_RUNS: usize = 200;
pub const DEFAULT_MCP_DIFF_MAX_SCAN_BYTES: u64 = 64 * BYTES_PER_MB;
pub const DEFAULT_MCP_DIFF_TIMEOUT_MS: u64 = 5000;
pub const MAX_CROSS_SLOT_TARGETS: usize = 64;
pub const DIFF_CANCEL_CHECK_MASK: usize = 0x0FFF;
pub const DIFF_SIMD_BLOCK_BYTES: usize = 4096;
pub const DIFF_SUBBLOCK_SIMD_BYTES: usize = 64;
pub const DIFF_INTERRUPT_BLOCK_MASK: usize = 0x0F;
pub const DIFF_SAME_FILE_REUSE_WINDOW_BYTES: u64 = 64 * BYTES_PER_MB;
pub const DERIVED_SLOT_URI_PREFIX: &str = "derived://";
pub const MAX_DERIVED_SLOT_LABEL_BYTES: usize = 128;
pub const MAX_DERIVED_SLOT_PRODUCER_BYTES: usize = 128;

pub const JSONRPC_ERR_PARSE: i64 = -32700;
pub const JSONRPC_ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const JSONRPC_ERR_INVALID_PARAMS: i64 = -32602;
pub const JSONRPC_ERR_INTERNAL: i64 = -32603;
pub const MCP_PROTOCOL_VERSION_DEFAULT: &str = "2024-11-05";
pub const MCP_PROTOCOL_VERSION_STRUCTURED: &str = "2025-06-18";
pub const DEFAULT_HEAP_SNAPSHOT_THRESHOLD: u64 = 256 * BYTES_PER_MB;
pub const DEFAULT_FALLBACK_PAGE_SIZE: usize = 4096;
pub const DEFAULT_STREAM_CHUNK_BYTES: usize = 4 * BYTES_PER_MB as usize;
pub const DEFAULT_SEARCH_OVERLAP_BYTES: usize = 4 * BYTES_PER_KB as usize;
pub const DEFAULT_PREAD_WINDOW_BYTES: usize = BYTES_PER_MB as usize;
pub const DEFAULT_MMAP_RAM_FRACTION: f64 = 0.50;
pub const DEFAULT_MAX_MEMORY_FALLBACK: u64 = 256 * BYTES_PER_MB;
pub const DEFAULT_RDADVISE_MAX_CHUNK: usize = 512 * BYTES_PER_MB as usize;
pub const DEFAULT_MAX_OPEN_SLOTS: usize = 32;
pub const TOON_VIEWPORT_HEADER_RESERVE_BYTES: usize = 512;
pub const TOON_MAX_VIEWPORT_PANES: usize = 16;
pub const TOON_SCRATCH_MAX_RETAIN_BYTES: usize = BYTES_PER_MB as usize;
pub const TOON_SCRATCH_SHRINK_TARGET_BYTES: usize = 64 * BYTES_PER_KB as usize;
pub const TOON_HEX_STACK_BUF_LEN: usize = 18;
pub const TOON_MIN_HEX_DIGITS: usize = 8;
pub const MCP_TOON_INSTRUCTIONS: &str = "Tool responses and viewports use TOON v4.4 (Token-Oriented Object Notation, tab-delimited tables, 2-space indentation). Parse key: value fields and key[N\t]{col1\tcol2}: tables directly.";

pub const HEX_CHAR_DIVISOR: usize = 4;
pub const HEX_ESCAPE_LOOKAHEAD: usize = 3;
pub const HEX_ESCAPE_BYTE_LEN: usize = 4;

pub const PERCENT_FULL: u16 = 100;
pub const DEFAULT_FUZZY_SEARCH_LIMIT: usize = 100;
pub const PICKER_RECT_WIDTH: u16 = 85;
pub const PICKER_RECT_HEIGHT: u16 = 80;
pub const PICKER_INPUT_HEIGHT: u16 = 3;
pub const PICKER_PREVIEW_SPLIT: u16 = 45;

pub const RNG_MULT: u64 = 6364136223846793005;
pub const RNG_ADD: u64 = 1442695040888963407;
pub const DEFAULT_RNG_SEED: u64 = 1337;

pub const COLOR_SPLASH: (u8, u8, u8) = (180, 230, 255);
pub const COLOR_FLOW: (u8, u8, u8) = (0, 210, 255);
pub const COLOR_RAIN: (u8, u8, u8) = (70, 130, 180);
pub const COLOR_POOL_SURFACE: (u8, u8, u8) = (0, 190, 255);
pub const COLOR_POOL_SHALLOW: (u8, u8, u8) = (0, 110, 210);
pub const COLOR_POOL_MID: (u8, u8, u8) = (0, 60, 140);
pub const COLOR_POOL_DEEP: (u8, u8, u8) = (10, 25, 75);
pub const COLOR_GUIDE_FG: (u8, u8, u8) = (255, 255, 255);
pub const COLOR_GUIDE_BG: (u8, u8, u8) = (20, 35, 65);

pub const GLOW_BOOST_MAX: u16 = 75;
pub const SPAWN_CHANCE_DIVISOR: u32 = 12;
pub const FLICKER_INTERVAL: u64 = 4;
pub const HEX_NUM_DIGITS: u32 = 10;
pub const MAX_SPLASH_COUNT: u32 = 3;
pub const SPLASH_RANGE_X: u32 = 100;
pub const SPLASH_RANGE_Y: u32 = 80;

pub const TRANSFORMER_ID_HEX_SYMBOL: &str = "core.hex_symbol";
pub const TRANSFORMER_ID_PLAIN_TEXT: &str = "core.plain_text";
pub const PANE_ID_ADDRESS: &str = "address";
pub const PANE_ID_HEX: &str = "hex";
pub const PANE_ID_SYMBOL: &str = "symbol";
pub const PANE_ID_LINE_NUM: &str = "line_num";
pub const PANE_ID_CONTENT: &str = "content";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Hex,
    PlainText,
}

impl ViewMode {
    /// Pure state transition function returning the next view mode in sequence
    pub fn next(self) -> ViewMode {
        match self {
            ViewMode::Hex => ViewMode::PlainText,
            ViewMode::PlainText => ViewMode::Hex,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputMode {
    #[default]
    Normal,
    Insert,
}

// ---------------------------------------------------------------------------
// Pluggable viewer layout schema types
//
// These declarative types describe the structure of a rendered viewer as a set
// of horizontal columns (panes). They are hosted at config module scope so both
// the ui_module render loop and the buffered_file_module transformers can name
// and consume them. NOTE: layout_consts (e.g. ADDRESS_WIDTH_CHAR) intentionally
// remains in src/ui.rs and is NOT redefined here.
// ---------------------------------------------------------------------------

/// Semantic role of a visual layout column (pane).
///
/// `Header` = navigation/offset/address label panes (e.g. Address, Line Number,
/// File Offset). `Content` = actual file byte content panes (e.g. Hex Bytes,
/// printable ASCII characters, parsed fields).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneKind {
    /// Decorative / indexing / navigation label pane.
    Header,
    /// Main printable content pane.
    Content,
}

impl PaneKind {
    /// Returns true when this pane represents a navigation/offset/address label.
    pub const fn is_header(&self) -> bool {
        match self {
            PaneKind::Header => true,
            PaneKind::Content => false,
        }
    }

    /// Returns true when this pane represents actual file byte content.
    pub const fn is_content(&self) -> bool {
        match self {
            PaneKind::Header => false,
            PaneKind::Content => true,
        }
    }
}

/// Horizontal sizing behavior for a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneWidth {
    /// Exact reserved character-column count
    /// (e.g. `layout_consts::ADDRESS_WIDTH_CHAR`).
    Fixed(usize),
    /// Relative weight of the remaining horizontal space
    /// (e.g. Hex weight 2 vs Symbol weight 1 => Hex receives 2x residual width).
    Proportional(u16),
}

/// Declarative description of a single visual column (pane): its layout, header
/// label, programmatic identifier, and semantic role. Enables zero-cost,
/// declarative per-row size capacity calculations.
#[derive(Debug, Clone)]
pub struct PaneMetadata {
    /// Unique programmatic identifier (e.g. "address", "hex", "symbol").
    pub id: Cow<'static, str>,
    /// Human-readable header label displayed on the panel border.
    pub header: Cow<'static, str>,
    /// Horizontal sizing behavior.
    pub suggested_width: PaneWidth,
    /// Semantic role of the pane.
    pub kind: PaneKind,
    /// Pure, deterministic function mapping a per-row column count (`cols`, e.g.
    /// bytes-per-row) to the worst-case formatted character width this pane
    /// occupies on one row. Used for zero-allocation capacity pre-sizing.
    pub worst_case_chars_per_row: fn(cols: usize) -> usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SequenceResult {
    Complete(AppAction),
    Ambiguous(AppAction),
    Pending,
    NoMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerConfig {
    pub min_preview_width: u16,
    pub ignore_patterns: Vec<String>,
    pub use_gitignore: bool,
    pub match_limit: usize,
    pub preview_buffer_capacity: usize,
    pub preview_context_offset: u64,
    pub search_chunk_size: usize,
}

impl Default for PickerConfig {
    fn default() -> Self {
        Self {
            min_preview_width: 110,
            ignore_patterns: vec![
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
            use_gitignore: true,
            match_limit: 1000,
            preview_buffer_capacity: DEFAULT_FALLBACK_PAGE_SIZE,
            preview_context_offset: 64,
            search_chunk_size: DEFAULT_STREAM_CHUNK_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppAction {
    Quit,
    MoveCursorLeft,
    MoveCursorRight,
    MoveCursorUp,
    MoveCursorDown,
    ScrollDownPage,
    ScrollUpPage,
    ScrollToTop,
    ScrollToBottom,
    ToggleViewMode,
    ToggleFuzzyFinder,
    ConfirmSelection,
    DismissFinder,
    TypeChar(char),
    Backspace,
    Search,
    NextMatch,
    PrevMatch,
    CancelSearch,
    ToggleMatchesPicker,
    JumpToBufferTop,
    JumpToBufferBottom,
    NextSlot,
    PrevSlot,
    ToggleSlotSwitcher,
    CloseSlot,
    ShowHelpModal,
    OpenGotoPrompt,
    TogglePinsPicker,
    TogglePinRegion,
    CompareSlots,
    NextDiff,
    PrevDiff,
    CrossSlotSearch,
    OpenDeriveModal,
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub title: Style,
    pub address: Style,
    pub style_null: Style,
    pub style_digit: Style,
    pub style_printable: Style,
    pub style_control: Style,
    pub style_other: Style,
    pub style_continuation: Style,
    pub separator: Style,
    pub empty: Style,
    pub search: Style,
    pub inc_search: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            title: Style::default().fg(Color::White).bold(),
            address: Style::default().fg(Color::DarkGray),
            style_null: Style::default().fg(Color::DarkGray),
            style_digit: Style::default().fg(Color::Yellow),
            style_printable: Style::default().fg(Color::Green),
            style_control: Style::default().fg(Color::Magenta),
            style_other: Style::default().fg(Color::Reset),
            style_continuation: Style::default().fg(Color::DarkGray),
            separator: Style::default().fg(Color::DarkGray),
            empty: Style::default().fg(Color::DarkGray),
            search: Style::default().bg(Color::Rgb(125, 68, 178)),
            inc_search: Style::default()
                .fg(Color::Rgb(30, 30, 63))
                .bg(Color::Rgb(255, 255, 3)),
        }
    }
}

pub const EMBEDDED_DEFAULT_THEME_VIM: &str = include_str!("../assets/shades_of_purple.vim");

impl Theme {
    const HIGHLIGHT_CMD_STR: &'static str = "hi";

    pub fn get_style(&self, category: ByteCategory) -> Style {
        match category {
            ByteCategory::Null => self.style_null,
            ByteCategory::Digit => self.style_digit,
            ByteCategory::Printable => self.style_printable,
            ByteCategory::Control => self.style_control,
            ByteCategory::Other => self.style_other,
        }
    }

    /// Parses the embedded `assets/shades_of_purple.vim` theme with zero runtime
    /// filesystem dependency on `./assets/shades_of_purple.vim`.
    pub fn default_embedded() -> Self {
        Self::from_str_with_source(EMBEDDED_DEFAULT_THEME_VIM, "<embedded shades_of_purple.vim>")
            .unwrap_or_default()
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let path_ref = path.as_ref();
        let content = std::fs::read_to_string(path_ref)
            .map_err(|e| format!("{}: {}", path_ref.display(), e))?;
        Self::from_str_with_source(&content, &path_ref.display().to_string())
    }

    pub fn from_str_with_source(content: &str, source_label: &str) -> Result<Self, String> {
        let style_mapping = Self::parse_vim_theme_str(content, source_label)?;
        if style_mapping.is_empty() {
            return Err(format!(
                "{}: theme file contains no valid 'hi' highlight directives",
                source_label
            ));
        }

        let get_color = |group: &str, key: &str| -> Option<Color> {
            let val = style_mapping.get(group)?.get(key)?;
            if val.eq_ignore_ascii_case("NONE") {
                return None;
            }
            std::str::FromStr::from_str(val).ok()
        };

        let title_fg = get_color("statusline", "guifg").unwrap_or(Color::White);
        let title_bg = get_color("statusline", "guibg").unwrap_or(Color::Reset);
        let title_style = Style::default().fg(title_fg).bg(title_bg);

        let normal_fg = get_color("normal", "guifg").unwrap_or(Color::Reset);
        let normal_bg = get_color("normal", "guibg").unwrap_or(Color::Reset);
        let normal_style = Style::default().fg(normal_fg).bg(normal_bg);

        let linenr_fg = get_color("linenr", "guifg").unwrap_or(Color::DarkGray);
        let linenr_style = Style::default().fg(linenr_fg);

        let constant_fg = get_color("constant", "guifg").unwrap_or(Color::Yellow);
        let comment_fg = get_color("comment", "guifg").unwrap_or(Color::DarkGray);
        let special_fg = get_color("special", "guifg").unwrap_or(Color::Magenta);
        let string_fg = get_color("string", "guifg").unwrap_or(Color::Green);

        let search_fg = get_color("search", "guifg");
        let search_bg = get_color("search", "guibg").unwrap_or(Color::Rgb(125, 68, 178));
        let mut search_style = Style::default().bg(search_bg);
        if let Some(fg) = search_fg {
            search_style = search_style.fg(fg);
        }

        let inc_search_fg = get_color("incsearch", "guifg").unwrap_or(Color::Rgb(30, 30, 63));
        let inc_search_bg = get_color("incsearch", "guibg").unwrap_or(Color::Rgb(255, 255, 3));
        let inc_search_style = Style::default().fg(inc_search_fg).bg(inc_search_bg);

        Ok(Self {
            title: title_style,
            address: linenr_style,
            style_null: Style::default().fg(comment_fg),
            style_digit: Style::default().fg(constant_fg),
            style_printable: Style::default().fg(string_fg),
            style_control: Style::default().fg(special_fg),
            style_other: normal_style,
            style_continuation: Style::default().fg(comment_fg),
            separator: Style::default().fg(comment_fg),
            empty: Style::default().fg(comment_fg),
            search: search_style,
            inc_search: inc_search_style,
        })
    }

    fn parse_vim_theme_str(
        content: &str,
        source_label: &str,
    ) -> Result<HashMap<String, HashMap<String, String>>, String> {
        let mut style_mapping = HashMap::new();

        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('"') {
                continue;
            }
            let mut fragments = trimmed.split_whitespace();
            let Some(cmd) = fragments.next() else {
                continue;
            };
            if cmd != Self::HIGHLIGHT_CMD_STR && cmd != "highlight" && cmd != "hi!" {
                continue;
            }
            let Some(name) = fragments.next() else {
                return Err(format!(
                    "{}:{}: incomplete highlight directive (missing group name)",
                    source_label, line_no
                ));
            };
            if matches!(name, "clear" | "link" | "default") {
                continue;
            }

            let mut values = HashMap::new();
            for token in fragments {
                let Some((key, value)) = token.split_once('=') else {
                    return Err(format!(
                        "{}:{}: invalid highlight attribute '{}' (expected key=value)",
                        source_label, line_no, token
                    ));
                };
                if matches!(key, "guifg" | "guibg")
                    && !value.eq_ignore_ascii_case("NONE")
                    && <Color as std::str::FromStr>::from_str(value).is_err()
                {
                    return Err(format!(
                        "{}:{}: invalid color '{}' for '{}'",
                        source_label, line_no, value, key
                    ));
                }
                values.insert(key.to_string(), value.to_string());
            }

            style_mapping.insert(name.to_lowercase(), values);
        }

        Ok(style_mapping)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewKeyBindings {
    pub view_id: String,
    pub mappings: HashMap<(KeyCode, KeyModifiers), AppAction>,
}

impl ViewKeyBindings {
    pub fn new(view_id: impl Into<String>) -> Self {
        Self {
            view_id: view_id.into(),
            mappings: HashMap::new(),
        }
    }

    pub fn register(&mut self, code: KeyCode, mods: KeyModifiers, action: AppAction) {
        let (norm_code, norm_mods) = KeyBindings::normalize_key_event(code, mods);
        self.mappings.insert((norm_code, norm_mods), action);
    }

    pub fn resolve(&self, code: KeyCode, mods: KeyModifiers) -> Option<AppAction> {
        let (norm_code, norm_mods) = KeyBindings::normalize_key_event(code, mods);
        self.mappings.get(&(norm_code, norm_mods)).cloned()
    }
}

#[derive(Debug, Clone)]
pub struct KeyBindings {
    pub mappings: HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            mappings: build_default_key_mappings(),
        }
    }
}

fn build_default_key_mappings(
) -> HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction> {
    let mut map = HashMap::new();
    populate_normal_nav_keys(&mut map);
    populate_normal_action_keys(&mut map);
    populate_insert_mode_keys(&mut map);
    map
}

#[allow(clippy::type_complexity)]
fn populate_normal_nav_keys(
    map: &mut HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction>,
) {
    let n = InputMode::Normal;
    map.insert((n, vec![(KeyCode::Char('h'), KeyModifiers::NONE)]), AppAction::MoveCursorLeft);
    map.insert((n, vec![(KeyCode::Char('l'), KeyModifiers::NONE)]), AppAction::MoveCursorRight);
    map.insert((n, vec![(KeyCode::Char('k'), KeyModifiers::NONE)]), AppAction::MoveCursorUp);
    map.insert((n, vec![(KeyCode::Char('j'), KeyModifiers::NONE)]), AppAction::MoveCursorDown);
    map.insert((n, vec![(KeyCode::Left, KeyModifiers::NONE)]), AppAction::MoveCursorLeft);
    map.insert((n, vec![(KeyCode::Right, KeyModifiers::NONE)]), AppAction::MoveCursorRight);
    map.insert((n, vec![(KeyCode::Up, KeyModifiers::NONE)]), AppAction::MoveCursorUp);
    map.insert((n, vec![(KeyCode::Down, KeyModifiers::NONE)]), AppAction::MoveCursorDown);
    map.insert((n, vec![(KeyCode::Char('d'), KeyModifiers::CONTROL)]), AppAction::ScrollDownPage);
    map.insert((n, vec![(KeyCode::Char('u'), KeyModifiers::CONTROL)]), AppAction::ScrollUpPage);
    map.insert(
        (n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('g'), KeyModifiers::NONE)]),
        AppAction::ScrollToTop,
    );
    map.insert((n, vec![(KeyCode::Char('G'), KeyModifiers::SHIFT)]), AppAction::ScrollToBottom);
    map.insert(
        (n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('b'), KeyModifiers::NONE)]),
        AppAction::JumpToBufferTop,
    );
    map.insert(
        (n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('B'), KeyModifiers::SHIFT)]),
        AppAction::JumpToBufferBottom,
    );
}

#[allow(clippy::type_complexity)]
fn populate_normal_action_keys(
    map: &mut HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction>,
) {
    let n = InputMode::Normal;
    map.insert((n, vec![(KeyCode::Char('q'), KeyModifiers::NONE)]), AppAction::Quit);
    map.insert((n, vec![(KeyCode::Char('v'), KeyModifiers::NONE)]), AppAction::ToggleViewMode);
    map.insert((n, vec![(KeyCode::Char('p'), KeyModifiers::CONTROL)]), AppAction::ToggleFuzzyFinder);
    map.insert((n, vec![(KeyCode::Enter, KeyModifiers::NONE)]), AppAction::ConfirmSelection);
    map.insert((n, vec![(KeyCode::Char('/'), KeyModifiers::NONE)]), AppAction::Search);
    map.insert((n, vec![(KeyCode::Char('n'), KeyModifiers::NONE)]), AppAction::NextMatch);
    map.insert((n, vec![(KeyCode::Char('N'), KeyModifiers::SHIFT)]), AppAction::PrevMatch);
    map.insert(
        (n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('/'), KeyModifiers::NONE)]),
        AppAction::ToggleMatchesPicker,
    );
    map.insert((n, vec![(KeyCode::Char('c'), KeyModifiers::CONTROL)]), AppAction::CancelSearch);
    map.insert((n, vec![(KeyCode::Esc, KeyModifiers::NONE)]), AppAction::DismissFinder);
    map.insert((n, vec![(KeyCode::Char(']'), KeyModifiers::NONE), (KeyCode::Char('s'), KeyModifiers::NONE)]), AppAction::NextSlot);
    map.insert((n, vec![(KeyCode::Char('['), KeyModifiers::NONE), (KeyCode::Char('s'), KeyModifiers::NONE)]), AppAction::PrevSlot);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('s'), KeyModifiers::NONE)]), AppAction::ToggleSlotSwitcher);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('x'), KeyModifiers::NONE)]), AppAction::CloseSlot);
    map.insert((n, vec![(KeyCode::Char('?'), KeyModifiers::NONE)]), AppAction::ShowHelpModal);
    map.insert((n, vec![(KeyCode::Char(':'), KeyModifiers::NONE)]), AppAction::OpenGotoPrompt);
    map.insert((n, vec![(KeyCode::Char('m'), KeyModifiers::NONE)]), AppAction::TogglePinRegion);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('m'), KeyModifiers::NONE)]), AppAction::TogglePinsPicker);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('d'), KeyModifiers::NONE)]), AppAction::CompareSlots);
    map.insert((n, vec![(KeyCode::Char(']'), KeyModifiers::NONE), (KeyCode::Char('d'), KeyModifiers::NONE)]), AppAction::NextDiff);
    map.insert((n, vec![(KeyCode::Char('['), KeyModifiers::NONE), (KeyCode::Char('d'), KeyModifiers::NONE)]), AppAction::PrevDiff);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('S'), KeyModifiers::SHIFT)]), AppAction::CrossSlotSearch);
    map.insert((n, vec![(KeyCode::Char('g'), KeyModifiers::NONE), (KeyCode::Char('t'), KeyModifiers::NONE)]), AppAction::OpenDeriveModal);
}

#[allow(clippy::type_complexity)]
fn populate_insert_mode_keys(
    map: &mut HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction>,
) {
    let i = InputMode::Insert;
    map.insert((i, vec![(KeyCode::Char('c'), KeyModifiers::CONTROL)]), AppAction::CancelSearch);
    map.insert((i, vec![(KeyCode::Esc, KeyModifiers::NONE)]), AppAction::DismissFinder);
    map.insert((i, vec![(KeyCode::Enter, KeyModifiers::NONE)]), AppAction::ConfirmSelection);
    map.insert((i, vec![(KeyCode::Char('n'), KeyModifiers::CONTROL)]), AppAction::MoveCursorDown);
    map.insert((i, vec![(KeyCode::Char('p'), KeyModifiers::CONTROL)]), AppAction::MoveCursorUp);
    map.insert((i, vec![(KeyCode::Down, KeyModifiers::NONE)]), AppAction::MoveCursorDown);
    map.insert((i, vec![(KeyCode::Up, KeyModifiers::NONE)]), AppAction::MoveCursorUp);
    map.insert((i, vec![(KeyCode::Backspace, KeyModifiers::NONE)]), AppAction::Backspace);
}

impl KeyBindings {
    /// Normalizes raw Crossterm key events into standardized Vim-style mappings.
    /// Standardizes all shift-modifier combinations and removes lock flags from lookups.
    pub fn normalize_key_event(code: KeyCode, mods: KeyModifiers) -> (KeyCode, KeyModifiers) {
        match code {
            KeyCode::Char(c) => {
                // Non-alphabetic punctuation (e.g. '?', ':', '/') has no case distinction;
                // strip SHIFT so terminals reporting (Char('?'), SHIFT) match (Char('?'), NONE).
                let is_case_invariant = c.to_uppercase().eq(c.to_lowercase());
                if is_case_invariant {
                    (KeyCode::Char(c), mods - KeyModifiers::SHIFT)
                } else if c.is_uppercase() {
                    (KeyCode::Char(c), mods | KeyModifiers::SHIFT)
                } else if mods.contains(KeyModifiers::SHIFT) {
                    let upper = c.to_uppercase().next().unwrap_or(c);
                    (KeyCode::Char(upper), mods | KeyModifiers::SHIFT)
                } else {
                    (KeyCode::Char(c), mods)
                }
            }
            _ => (code, mods),
        }
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let path_ref = path.as_ref();
        let content = std::fs::read_to_string(path_ref)
            .map_err(|e| format!("{}: {}", path_ref.display(), e))?;
        Self::from_str_with_source(&content, &path_ref.display().to_string())
    }

    pub fn from_str_with_source(content: &str, source_label: &str) -> Result<Self, String> {
        let mut bindings = Self::default();
        let mut remapped_actions = std::collections::HashSet::new();

        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('"') || trimmed.starts_with('#') {
                continue;
            }

            let fragments: Vec<&str> = trimmed.split_whitespace().collect();
            if fragments.len() != 3 {
                return Err(format!(
                    "{}:{}: expected '<mode> <keys> <action>', got '{}'",
                    source_label, line_no, trimmed
                ));
            }
            let mode = match fragments[0] {
                "nmap" | "map" => InputMode::Normal,
                "imap" => InputMode::Insert,
                other => {
                    return Err(format!(
                        "{}:{}: unknown keymap mode '{}' (expected nmap, imap, or map)",
                        source_label, line_no, other
                    ));
                }
            };
            let seq = Self::parse_sequence(fragments[1]).ok_or_else(|| {
                format!(
                    "{}:{}: invalid key sequence '{}'",
                    source_label, line_no, fragments[1]
                )
            })?;
            let action = Self::parse_action(fragments[2]).map_err(|e| {
                format!("{}:{}: {}", source_label, line_no, e)
            })?;
            if remapped_actions.insert((mode, action)) {
                bindings
                    .mappings
                    .retain(|(m, _), act| !(*m == mode && *act == action));
            }
            bindings.mappings.insert((mode, seq), action);
        }
        Ok(bindings)
    }

    pub fn resolve_sequence(
        &self,
        mode: InputMode,
        seq: &[(KeyCode, KeyModifiers)],
    ) -> SequenceResult {
        if seq.is_empty() {
            return SequenceResult::NoMatch;
        }

        // Step 1: Insert Mode standard character entry fallback
        if mode == InputMode::Insert && seq.len() == 1 {
            let (code, mods) = seq[0];
            match code {
                KeyCode::Char(c) => {
                    if !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT) {
                        return SequenceResult::Complete(AppAction::TypeChar(c));
                    }
                }
                KeyCode::Backspace => {
                    return SequenceResult::Complete(AppAction::Backspace);
                }
                _ => {}
            }
        }

        // Step 2: Direct lookup in mappings without heap allocations
        let exact_match = self
            .mappings
            .iter()
            .find(|((m, k), _)| *m == mode && k.as_slice() == seq)
            .map(|(_, &action)| action);

        // Step 3: Prefix scanning
        let is_prefix = self
            .mappings
            .keys()
            .any(|(m, k)| *m == mode && k.len() > seq.len() && k[..seq.len()] == *seq);

        match (exact_match, is_prefix) {
            (Some(action), true) => SequenceResult::Ambiguous(action),
            (Some(action), false) => SequenceResult::Complete(action),
            (None, true) => SequenceResult::Pending,
            (None, false) => SequenceResult::NoMatch,
        }
    }

    pub fn parse_sequence(seq_str: &str) -> Option<Vec<(KeyCode, KeyModifiers)>> {
        let mut seq = Vec::new();
        let mut chars = seq_str.chars().peekable();
        while let Some(&c) = chars.peek() {
            if c == '<' {
                // Find closing '>'
                let mut combo = String::new();
                chars.next(); // consume '<'
                combo.push('<');
                let mut closed = false;
                for nc in chars.by_ref() {
                    combo.push(nc);
                    if nc == '>' {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return None;
                }
                let key = Self::parse_key_combo_inner(&combo)?;
                seq.push(key);
            } else {
                let c = chars.next()?;
                let key = if c.is_uppercase() {
                    (KeyCode::Char(c), KeyModifiers::SHIFT)
                } else {
                    (KeyCode::Char(c), KeyModifiers::NONE)
                };
                seq.push(key);
            }
        }
        if seq.is_empty() { None } else { Some(seq) }
    }

    pub fn parse_key_combo(key: &str) -> Option<(KeyCode, KeyModifiers)> {
        Self::parse_key_combo_inner(key)
    }

    fn parse_key_combo_inner(key: &str) -> Option<(KeyCode, KeyModifiers)> {
        if key.starts_with('<') && key.ends_with('>') {
            let mut inner = &key[1..key.len() - 1];
            let mut mods = KeyModifiers::NONE;

            loop {
                if inner.starts_with("C-") && inner.len() > 2 {
                    mods |= KeyModifiers::CONTROL;
                    inner = &inner[2..];
                } else if inner.starts_with("S-") && inner.len() > 2 {
                    mods |= KeyModifiers::SHIFT;
                    inner = &inner[2..];
                } else if inner.starts_with("A-") && inner.len() > 2 {
                    mods |= KeyModifiers::ALT;
                    inner = &inner[2..];
                } else {
                    break;
                }
            }

            match inner {
                "Enter" => Some((KeyCode::Enter, mods)),
                "Esc" => Some((KeyCode::Esc, mods)),
                "Up" => Some((KeyCode::Up, mods)),
                "Down" => Some((KeyCode::Down, mods)),
                "Left" => Some((KeyCode::Left, mods)),
                "Right" => Some((KeyCode::Right, mods)),
                "BS" | "Backspace" => Some((KeyCode::Backspace, mods)),
                "Tab" => Some((KeyCode::Tab, mods)),
                "PageUp" | "PgUp" => Some((KeyCode::PageUp, mods)),
                "PageDown" | "PgDn" => Some((KeyCode::PageDown, mods)),
                _ => {
                    if inner.len() == 1 {
                        let c = inner.chars().next()?;
                        Some((KeyCode::Char(c), mods))
                    } else {
                        None
                    }
                }
            }
        } else {
            let c = key.chars().next()?;
            if c.is_uppercase() {
                Some((KeyCode::Char(c), KeyModifiers::SHIFT))
            } else {
                Some((KeyCode::Char(c), KeyModifiers::NONE))
            }
        }
    }

    /// Maps action strings to our abstract AppAction enum, failing loudly on unknown identifiers.
    pub fn parse_action(action: &str) -> Result<AppAction, String> {
        match action {
            "Quit" => Ok(AppAction::Quit),
            "MoveCursorLeft" => Ok(AppAction::MoveCursorLeft),
            "MoveCursorRight" => Ok(AppAction::MoveCursorRight),
            "MoveCursorUp" => Ok(AppAction::MoveCursorUp),
            "MoveCursorDown" => Ok(AppAction::MoveCursorDown),
            "ScrollDownPage" => Ok(AppAction::ScrollDownPage),
            "ScrollUpPage" => Ok(AppAction::ScrollUpPage),
            "ScrollToTop" => Ok(AppAction::ScrollToTop),
            "ScrollToBottom" => Ok(AppAction::ScrollToBottom),
            "ToggleViewMode" => Ok(AppAction::ToggleViewMode),
            "ToggleFuzzyFinder" => Ok(AppAction::ToggleFuzzyFinder),
            "ConfirmSelection" => Ok(AppAction::ConfirmSelection),
            "DismissFinder" => Ok(AppAction::DismissFinder),
            "Search" => Ok(AppAction::Search),
            "NextMatch" => Ok(AppAction::NextMatch),
            "PrevMatch" => Ok(AppAction::PrevMatch),
            "CancelSearch" => Ok(AppAction::CancelSearch),
            "ToggleMatchesPicker" => Ok(AppAction::ToggleMatchesPicker),
            "JumpToBufferTop" => Ok(AppAction::JumpToBufferTop),
            "JumpToBufferBottom" => Ok(AppAction::JumpToBufferBottom),
            "NextSlot" => Ok(AppAction::NextSlot),
            "PrevSlot" => Ok(AppAction::PrevSlot),
            "ToggleSlotSwitcher" => Ok(AppAction::ToggleSlotSwitcher),
            "CloseSlot" => Ok(AppAction::CloseSlot),
            "ShowHelpModal" => Ok(AppAction::ShowHelpModal),
            "OpenGotoPrompt" => Ok(AppAction::OpenGotoPrompt),
            "TogglePinsPicker" => Ok(AppAction::TogglePinsPicker),
            "TogglePinRegion" => Ok(AppAction::TogglePinRegion),
            "CompareSlots" => Ok(AppAction::CompareSlots),
            "NextDiff" => Ok(AppAction::NextDiff),
            "PrevDiff" => Ok(AppAction::PrevDiff),
            "CrossSlotSearch" => Ok(AppAction::CrossSlotSearch),
            "OpenDeriveModal" => Ok(AppAction::OpenDeriveModal),
            _ => Err(format!("unknown keymap action '{}'", action)),
        }
    }

    /// Returns the deterministic human-readable shortcut string bound to an action,
    /// preferring Normal mode and shorter canonical key labels (e.g. `"h"` over `"Left"`).
    pub fn get_shortcut_string(&self, action: AppAction) -> String {
        self.mappings
            .iter()
            .filter(|(_, act)| **act == action)
            .map(|((mode, seq), _)| {
                let label = Self::format_sequence_vim(seq);
                (*mode != InputMode::Normal, seq.len(), label.len(), label)
            })
            .min()
            .map(|(_, _, _, label)| label)
            .unwrap_or_else(|| "Unbound".to_string())
    }

    /// Formats a key sequence in human-readable Vim notation (e.g., `"g"`, `"<C-p>"`).
    pub fn format_sequence_label(seq: &[(KeyCode, KeyModifiers)]) -> String {
        Self::format_sequence_vim(seq)
    }

    /// Returns all sorted `(remaining_keys, action)` continuations for a pending chord prefix.
    pub fn continuations_for_prefix(
        &self,
        mode: InputMode,
        prefix: &[(KeyCode, KeyModifiers)],
    ) -> Vec<(String, AppAction)> {
        if prefix.is_empty() {
            return Vec::new();
        }
        let mut items: Vec<(String, AppAction)> = self
            .mappings
            .iter()
            .filter(|((m, seq), _)| {
                *m == mode && seq.len() > prefix.len() && seq[..prefix.len()] == *prefix
            })
            .map(|((_, seq), &act)| (Self::format_sequence_vim(&seq[prefix.len()..]), act))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }

    fn format_sequence_vim(seq: &[(KeyCode, KeyModifiers)]) -> String {
        seq.iter()
            .map(|&(code, mods)| Self::format_shortcut_vim(code, mods))
            .collect::<Vec<String>>()
            .join("")
    }

    /// Formats KeyCodes and modifiers back into standard Vim notation.
    fn format_shortcut_vim(code: KeyCode, mods: KeyModifiers) -> String {
        let mut parts = Vec::new();
        if mods.contains(KeyModifiers::CONTROL) {
            parts.push("C-");
        }
        if mods.contains(KeyModifiers::ALT) {
            parts.push("A-");
        }
        if mods.contains(KeyModifiers::SHIFT) {
            parts.push("S-");
        }

        if !parts.is_empty() {
            let inner = match code {
                KeyCode::Char(c) => c.to_string(),
                KeyCode::Enter => "Enter".to_string(),
                KeyCode::Esc => "Esc".to_string(),
                KeyCode::Up => "Up".to_string(),
                KeyCode::Down => "Down".to_string(),
                KeyCode::Left => "Left".to_string(),
                KeyCode::Right => "Right".to_string(),
                KeyCode::Backspace => "BS".to_string(),
                KeyCode::Tab => "Tab".to_string(),
                KeyCode::PageUp => "PgUp".to_string(),
                KeyCode::PageDown => "PgDn".to_string(),
                _ => "?".to_string(),
            };
            format!("<{}{}>", parts.join(""), inner)
        } else {
            match code {
                KeyCode::Char(c) => c.to_string(),
                KeyCode::Esc => "Esc".to_string(),
                KeyCode::Enter => "Enter".to_string(),
                KeyCode::Tab => "Tab".to_string(),
                KeyCode::Backspace => "Backspace".to_string(),
                KeyCode::Left => "Left".to_string(),
                KeyCode::Right => "Right".to_string(),
                KeyCode::Up => "Up".to_string(),
                KeyCode::Down => "Down".to_string(),
                KeyCode::PageUp => "PgUp".to_string(),
                KeyCode::PageDown => "PgDn".to_string(),
                _ => "?".to_string(),
            }
        }
    }
}

impl AppAction {
    /// Returns the brief, context-free functional description of this action.
    pub fn description(&self) -> &'static str {
        match self {
            AppAction::Quit => "Exit Viewer",
            AppAction::MoveCursorLeft => "Move Cursor Left",
            AppAction::MoveCursorRight => "Move Cursor Right",
            AppAction::MoveCursorUp => "Move Cursor Up",
            AppAction::MoveCursorDown => "Move Cursor Down",
            AppAction::ScrollDownPage => "Scroll Down Half Page",
            AppAction::ScrollUpPage => "Scroll Up Half Page",
            AppAction::ScrollToTop => "Jump to Top of File",
            AppAction::ScrollToBottom => "Jump to Bottom of File",
            AppAction::ToggleViewMode => "Toggle Hex / Plain Text",
            AppAction::ToggleFuzzyFinder => "Toggle Fuzzy File Finder",
            AppAction::ConfirmSelection => "Confirm File Selection",
            AppAction::DismissFinder => "Dismiss Fuzzy Finder",
            AppAction::TypeChar(_) => "Type Character",
            AppAction::Backspace => "Delete Character",
            AppAction::Search => "Trigger Search Prompt",
            AppAction::NextMatch => "Jump to Next Match",
            AppAction::PrevMatch => "Jump to Previous Match",
            AppAction::CancelSearch => "Cancel Search or Clear Highlights",
            AppAction::ToggleMatchesPicker => "Toggle Matches Picker",
            AppAction::JumpToBufferTop => "Jump to Top of Active Loaded Buffer",
            AppAction::JumpToBufferBottom => "Jump to Bottom of Active Loaded Buffer",
            AppAction::NextSlot => "Switch to Next Open Slot",
            AppAction::PrevSlot => "Switch to Previous Open Slot",
            AppAction::ToggleSlotSwitcher => "Open Slot Switcher",
            AppAction::CloseSlot => "Close Active Slot",
            AppAction::ShowHelpModal => "Toggle Help Modal",
            AppAction::OpenGotoPrompt => "Goto Offset Prompt",
            AppAction::TogglePinsPicker => "Open Pinned Regions Picker",
            AppAction::TogglePinRegion => "Pin / Unpin Region at Cursor",
            AppAction::CompareSlots => "Compare Open Slots (Diff)",
            AppAction::NextDiff => "Jump to Next Diff",
            AppAction::PrevDiff => "Jump to Previous Diff",
            AppAction::CrossSlotSearch => "Cross-Slot Search",
            AppAction::OpenDeriveModal => "Derive / Carve Slot",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GrepSearchState {
    pub query: String,
    pub matches: Vec<crate::search::GrepMatch>,
    pub active_match_index: Option<usize>,
    pub is_searching: bool,
    pub error: Option<String>,
    pub has_more_forward: bool,
    pub has_more_backward: bool,
    pub cancel_token: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub history: crate::search_context::SearchHistory,
}

#[derive(Debug, Clone)]
pub struct TuiRuntimeConfig {
    pub app: crate::app_config::AppConfig,
    pub theme: Theme,
    pub bindings: KeyBindings,
    pub picker: PickerConfig,
}

impl Default for TuiRuntimeConfig {
    fn default() -> Self {
        let app = crate::app_config::AppConfig::default();
        let picker = app.to_picker_config();
        Self {
            app,
            theme: Theme::default_embedded(),
            bindings: KeyBindings::default(),
            picker,
        }
    }
}

impl TuiRuntimeConfig {
    pub fn from_app_config(app: crate::app_config::AppConfig) -> Result<Self, crate::app_config::ConfigError> {
        let theme = app.load_theme()?;
        let bindings = app.load_keybindings()?;
        let picker = app.to_picker_config();
        Ok(Self {
            app,
            theme,
            bindings,
            picker,
        })
    }
}
