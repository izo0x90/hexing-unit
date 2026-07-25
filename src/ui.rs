use crate::Result;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Widget},
};

use crate::buffered_file::BufferedFileView;
use crate::config::ViewMode;
use crate::engine::FileEngine;
use crate::welcome::WelcomeComponent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterState {
    Normal,
    SearchPrompt,
    BackgroundSearch,
    LoadingBlock,
    CancelSearchPrompt,
}

#[derive(Debug, Clone)]
pub enum DeferredTask {
    LoadFile(std::path::PathBuf),
    LoadFileAtOffset(std::path::PathBuf, u64),
    ScrollToTop,
    ScrollToBottom,
    StartSearch { query: String, offset: u64 },
}

// Layout Constants & Dimension Metrics
pub mod layout_consts {
    pub const CHARS_PER_HEX_BYTE: u16 = 2;
    pub const BORDER_CHARS_COUNT: u16 = 2;

    pub const ADDRESS_SEPARATOR_WIDTH_CHAR: u16 = 1;
    pub const ADDRESS_SECTION_WIDTH_CHAR: u16 = 8;
    pub const ADDRESS_SECTION_COUNT: u16 = 2;
    pub const ADDRESS_WIDTH_CHAR: u16 =
        (ADDRESS_SECTION_WIDTH_CHAR * ADDRESS_SECTION_COUNT * CHARS_PER_HEX_BYTE)
            + ADDRESS_SEPARATOR_WIDTH_CHAR * (ADDRESS_SECTION_COUNT - 1);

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
    pub const LARGE_LAYOUT_BREAKPOINT: u16 = 95;
    pub const MEDIUM_LAYOUT_BREAKPOINT: u16 = 65;

    /// The absolute minimum number of file bytes displayed per line.
    /// Prevents layout collapse and division-by-zero on ultra-narrow terminal screens.
    pub const MIN_BYTES_PER_LINE: usize = 8;

    pub const ADDRESS_PREFIX_PADDING: u16 = 13;
    pub const FINDER_PREVIEW_COLUMN_DIVISOR: usize = 4;
    pub const FINDER_PREVIEW_SEPARATOR_STRIDE: u16 = 3;

    pub const MULTI_KEY_TIMEOUT_MS: u64 = 500;
    pub const ANIMATION_TICK_RATE_MS: u64 = 30;
    pub const IDLE_LOOP_SLEEP_MS: u64 = 1;
    pub const EVENT_POLL_TIMEOUT_MS: u64 = 5;
}

use crate::buffered_file::{classify_byte, special_chars};

use crate::config::{AppAction, InputMode, KeyBindings, PickerConfig, SequenceResult, Theme};
use crate::config::PaneWidth;

pub fn pane_width_to_constraint(width: PaneWidth) -> Constraint {
    match width {
        PaneWidth::Fixed(chars) => {
            let clamped = chars.min(u16::MAX as usize) as u16;
            Constraint::Length(clamped)
        }
        PaneWidth::Proportional(weight) => Constraint::Fill(weight),
    }
}

pub enum AppLayer {
    Welcome(WelcomeComponent),
    Hex {
        component: HexViewComponent,
    },
    PlainText {
        component: PlainTextViewComponent,
    },
    FuzzyFinder(Box<crate::picker::PickerComponent>),
}

impl AppLayer {
    pub fn input_mode(&self) -> InputMode {
        match self {
            AppLayer::Welcome(_) => InputMode::Normal,
            AppLayer::Hex { .. } => InputMode::Normal,
            AppLayer::PlainText { .. } => InputMode::Normal,
            AppLayer::FuzzyFinder(_) => InputMode::Insert,
        }
    }
}

pub enum AppSignal {
    Quit,
    MarkDirty,
    PopLayer,
    PushLayer(AppLayer),
    ReplaceBase(AppLayer),
    ToggleViewMode,
    LoadFile(std::path::PathBuf),
    LoadFileAtOffset(std::path::PathBuf, u64),
    LoadMoreGrepMatches(bool),
    RequestSlide(i64, i64),
    JumpToOffset(u64),
    JumpToBufferTop,
    JumpToBufferBottom,
}

impl std::fmt::Debug for AppSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppSignal::Quit => write!(f, "Quit"),
            AppSignal::MarkDirty => write!(f, "MarkDirty"),
            AppSignal::PopLayer => write!(f, "PopLayer"),
            AppSignal::PushLayer(_) => write!(f, "PushLayer(..)"),
            AppSignal::ReplaceBase(_) => write!(f, "ReplaceBase(..)"),
            AppSignal::ToggleViewMode => write!(f, "ToggleViewMode"),
            AppSignal::LoadFile(p) => write!(f, "LoadFile({:?})", p),
            AppSignal::LoadFileAtOffset(p, offset) => {
                write!(f, "LoadFileAtOffset({:?}, {})", p, offset)
            }
            AppSignal::LoadMoreGrepMatches(forward) => {
                write!(f, "LoadMoreGrepMatches({})", forward)
            }
            AppSignal::RequestSlide(delta, b_delta) => {
                write!(f, "RequestSlide({}, {})", delta, b_delta)
            }
            AppSignal::JumpToOffset(offset) => {
                write!(f, "JumpToOffset({})", offset)
            }
            AppSignal::JumpToBufferTop => write!(f, "JumpToBufferTop"),
            AppSignal::JumpToBufferBottom => write!(f, "JumpToBufferBottom"),
        }
    }
}

pub struct AppContext<'a> {
    pub cols: usize,
    pub rows: usize,
    pub viewport_bytes_len: usize,
    pub input_mode: &'a mut InputMode,
    pub signals: &'a mut Vec<AppSignal>,
}

impl<'a> AppContext<'a> {
    pub fn emit(&mut self, signal: AppSignal) {
        self.signals.push(signal);
    }
}

pub trait Component {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HexViewComponent {
    pub local_row: usize,
    pub local_col: usize,
}

impl HexViewComponent {
    pub fn sync_local_cursor(
        &mut self,
        global_cursor_offset: u64,
        file_view: &BufferedFileView,
        cols: usize,
    ) {
        let view_start = file_view.viewport_start_offset();
        if global_cursor_offset >= view_start {
            let relative_offset = (global_cursor_offset - view_start) as usize;
            if cols > 0 {
                self.local_row = relative_offset / cols;
                self.local_col = relative_offset % cols;
            }
        } else {
            self.local_row = 0;
            self.local_col = 0;
        }
    }
}

impl Component for HexViewComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        let cols = ctx.cols;
        let rows = ctx.rows;
        let viewport_bytes_len = ctx.viewport_bytes_len;

        let local_idx = self.local_row * cols + self.local_col;

        match action {
            AppAction::Quit => {
                ctx.emit(AppSignal::Quit);
                Ok(true)
            }
            AppAction::MoveCursorLeft => {
                if local_idx > 0 {
                    let new_idx = local_idx - 1;
                    self.local_row = new_idx / cols;
                    self.local_col = new_idx % cols;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::RequestSlide(-1, -1));
                }
                Ok(true)
            }
            AppAction::MoveCursorRight => {
                if local_idx + 1 < viewport_bytes_len {
                    let new_idx = local_idx + 1;
                    self.local_row = new_idx / cols;
                    self.local_col = new_idx % cols;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::RequestSlide(1, 1));
                }
                Ok(true)
            }
            AppAction::MoveCursorUp => {
                if self.local_row > 0 {
                    self.local_row -= 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::RequestSlide(-1, -(cols as i64)));
                }
                Ok(true)
            }
            AppAction::MoveCursorDown => {
                if (self.local_row + 1) * cols + self.local_col < viewport_bytes_len {
                    self.local_row += 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else if (self.local_row + 1) * cols < viewport_bytes_len {
                    self.local_row += 1;
                    self.local_col = (viewport_bytes_len - 1) % cols;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::RequestSlide(1, cols as i64));
                }
                Ok(true)
            }
            AppAction::ScrollDownPage => {
                let page_size_bytes = (rows * cols) as i64;
                ctx.emit(AppSignal::RequestSlide(rows as i64, page_size_bytes));
                Ok(true)
            }
            AppAction::ScrollUpPage => {
                let page_size_bytes = (rows * cols) as i64;
                ctx.emit(AppSignal::RequestSlide(-(rows as i64), -page_size_bytes));
                Ok(true)
            }
            AppAction::ScrollToTop => {
                ctx.emit(AppSignal::JumpToOffset(0));
                Ok(true)
            }
            AppAction::ScrollToBottom => {
                ctx.emit(AppSignal::JumpToOffset(u64::MAX));
                Ok(true)
            }
            AppAction::JumpToBufferTop => {
                ctx.emit(AppSignal::JumpToBufferTop);
                Ok(true)
            }
            AppAction::JumpToBufferBottom => {
                ctx.emit(AppSignal::JumpToBufferBottom);
                Ok(true)
            }
            AppAction::ToggleViewMode => {
                ctx.emit(AppSignal::ToggleViewMode);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlainTextViewComponent;

impl Component for PlainTextViewComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        let cols = ctx.cols;
        let rows = ctx.rows;
        match action {
            AppAction::Quit => {
                ctx.emit(AppSignal::Quit);
                Ok(true)
            }
            AppAction::ToggleViewMode => {
                ctx.emit(AppSignal::ToggleViewMode);
                Ok(true)
            }
            AppAction::MoveCursorUp => {
                ctx.emit(AppSignal::RequestSlide(-1, -(cols as i64)));
                Ok(true)
            }
            AppAction::MoveCursorDown => {
                ctx.emit(AppSignal::RequestSlide(1, cols as i64));
                Ok(true)
            }
            AppAction::ScrollDownPage => {
                let page_size_bytes = (rows * cols) as i64;
                ctx.emit(AppSignal::RequestSlide(rows as i64, page_size_bytes));
                Ok(true)
            }
            AppAction::ScrollUpPage => {
                let page_size_bytes = (rows * cols) as i64;
                ctx.emit(AppSignal::RequestSlide(-(rows as i64), -page_size_bytes));
                Ok(true)
            }
            AppAction::ScrollToTop => {
                ctx.emit(AppSignal::JumpToOffset(0));
                Ok(true)
            }
            AppAction::ScrollToBottom => {
                ctx.emit(AppSignal::JumpToOffset(u64::MAX));
                Ok(true)
            }
            AppAction::JumpToBufferTop => {
                ctx.emit(AppSignal::JumpToBufferTop);
                Ok(true)
            }
            AppAction::JumpToBufferBottom => {
                ctx.emit(AppSignal::JumpToBufferBottom);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

pub struct UIApp {
    pub engine: FileEngine,
    exit: bool,
    theme: Theme,
    pub bindings: KeyBindings,
    pub picker_config: PickerConfig,

    pub layers: Vec<AppLayer>,

    pub sequence_accumulator: Vec<(KeyCode, KeyModifiers)>,
    pub ambiguous_fallback: Option<AppAction>,
    pub last_key_time: Option<std::time::Instant>,

    pub footer_state: FooterState,
    pub pending_task: Option<DeferredTask>,
    pub search_input: String,
    pub input_mode: InputMode,
    pub pending_reload_action: Option<AppAction>,

    // Caching/State Retention
    last_area: Option<Rect>,               // Tracks screen area changes
    cached_layout: Option<LayoutSections>, // Remembers previous layout
}

pub struct MainView<'a> {
    theme: &'a Theme,
    bindings: &'a KeyBindings,
    layout: &'a LayoutSections,
    engine: &'a FileEngine,
    footer_state: FooterState,
    search_input: &'a str,
}

#[derive(Debug)]
#[allow(dead_code)]
struct LayoutSections {
    header: Rect,
    address: Rect,
    hex_view: Rect,
    str_view: Rect,
    footer: Rect,
    bytes_per_line: usize,
    visible_rows: usize,
}

impl UIApp {
    pub fn new(
        engine: FileEngine,
        picker_config: PickerConfig,
        initial_size: Rect,
    ) -> UIApp {
        let mut layers = Vec::new();
        if engine.file_view.is_some() {
            match engine.view_mode {
                ViewMode::Hex => {
                    layers.push(AppLayer::Hex {
                        component: HexViewComponent::default(),
                    });
                }
                ViewMode::PlainText => {
                    layers.push(AppLayer::PlainText {
                        component: PlainTextViewComponent,
                    });
                }
            }
        } else {
            layers.push(AppLayer::Welcome(WelcomeComponent::new()));
        }

        let cached_layout = Some(MainView::calculate_layouts(initial_size));
        let last_area = Some(initial_size);

        Self {
            engine,
            exit: false,
            theme: Theme::default(),
            bindings: KeyBindings::default(),
            picker_config,
            layers,
            sequence_accumulator: Vec::new(),
            ambiguous_fallback: None,
            last_key_time: None,
            footer_state: FooterState::Normal,
            pending_task: None,
            search_input: String::new(),
            input_mode: InputMode::Normal,
            pending_reload_action: None,
            last_area,
            cached_layout,
        }
    }

    pub fn load_theme<P: AsRef<std::path::Path>>(&mut self, path: P) -> Result<&mut Self> {
        self.theme = Theme::from_file(path)?;
        Ok(self)
    }

    pub fn get_cursor_offset(&self) -> u64 {
        self.engine.cursor_offset
    }

    pub fn is_dirty(&self) -> bool {
        self.engine.is_dirty
    }

    pub fn set_dirty(&mut self, dirty: bool) {
        self.engine.is_dirty = dirty;
    }

    pub fn bytes_per_line(&self) -> Option<usize> {
        self.cached_layout.as_ref().map(|l| l.bytes_per_line)
    }

    pub fn visible_rows(&self) -> Option<usize> {
        self.cached_layout.as_ref().map(|l| l.visible_rows)
    }

    pub fn replace_base_layer(&mut self, new_base: AppLayer) {
        if self.layers.is_empty() {
            self.layers.push(new_base);
        } else {
            self.layers[0] = new_base;
        }
        self.engine.is_dirty = true;
    }

    pub fn open_file(&mut self, path: std::path::PathBuf) -> crate::Result<()> {
        self.engine.open_file(path)?;
        let hex_layer = AppLayer::Hex {
            component: HexViewComponent::default(),
        };
        self.replace_base_layer(hex_layer);
        Ok(())
    }

    pub fn cancel_and_join_search(&mut self) {
        self.engine.cancel_and_join_search();
        if self.footer_state == FooterState::BackgroundSearch
            || self.footer_state == FooterState::CancelSearchPrompt
        {
            self.footer_state = FooterState::Normal;
        }
    }

    pub fn active_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.engine.active_pane_line(pane_idx, line_idx)
    }

    pub fn handle_signal(
        &mut self,
        signal: AppSignal,
        cols: usize,
        rows: usize,
    ) -> crate::Result<()> {
        match signal {
            AppSignal::Quit => {
                self.cancel_and_join_search();
                self.exit = true;
            }
            AppSignal::MarkDirty => {
                self.engine.is_dirty = true;
            }
            AppSignal::PopLayer => {
                self.layers.pop();
                self.engine.is_dirty = true;
            }
            AppSignal::PushLayer(layer) => {
                self.layers.push(layer);
                self.engine.is_dirty = true;
            }
            AppSignal::ReplaceBase(new_base) => {
                self.replace_base_layer(new_base);
            }
            AppSignal::ToggleViewMode => {
                let next_mode = self.engine.view_mode.next();
                self.engine.set_view_mode(next_mode);
                let new_base = match next_mode {
                    ViewMode::Hex => AppLayer::Hex {
                        component: HexViewComponent::default(),
                    },
                    ViewMode::PlainText => AppLayer::PlainText {
                        component: PlainTextViewComponent,
                    },
                };
                self.replace_base_layer(new_base);
            }
            AppSignal::LoadFile(path) => {
                self.cancel_and_join_search();
                self.footer_state = FooterState::LoadingBlock;
                self.pending_task = Some(DeferredTask::LoadFile(path));
                self.engine.is_dirty = true;
            }
            AppSignal::LoadFileAtOffset(path, offset) => {
                self.cancel_and_join_search();
                self.footer_state = FooterState::LoadingBlock;
                self.pending_task = Some(DeferredTask::LoadFileAtOffset(path, offset));
                self.engine.is_dirty = true;
            }
            AppSignal::LoadMoreGrepMatches(forward) => {
                let active_cursor_offset = self.engine.cursor_offset;
                let load_offset = if forward {
                    self.engine
                        .grep_state
                        .matches
                        .last()
                        .map(|m| m.end)
                        .unwrap_or(active_cursor_offset)
                } else {
                    self.engine
                        .grep_state
                        .matches
                        .first()
                        .map(|m| m.start)
                        .unwrap_or(active_cursor_offset)
                };

                self.pending_task = Some(DeferredTask::StartSearch {
                    query: self.engine.grep_state.query.clone(),
                    offset: load_offset,
                });
                self.engine.is_dirty = true;
            }
            AppSignal::JumpToBufferTop => {
                self.engine
                    .handle_signal(crate::engine::EngineSignal::JumpToBufferTop, cols, rows)?;
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        component.sync_local_cursor(self.engine.cursor_offset, fv, cols);
                    }
                }
            }
            AppSignal::JumpToBufferBottom => {
                self.engine
                    .handle_signal(crate::engine::EngineSignal::JumpToBufferBottom, cols, rows)?;
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        component.sync_local_cursor(self.engine.cursor_offset, fv, cols);
                    }
                }
            }
            AppSignal::RequestSlide(row_delta, byte_delta) => {
                self.engine.handle_signal(
                    crate::engine::EngineSignal::RequestSlide {
                        row_delta,
                        byte_delta,
                    },
                    cols,
                    rows,
                )?;
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        component.sync_local_cursor(self.engine.cursor_offset, fv, cols);
                    }
                }
            }
            AppSignal::JumpToOffset(target_offset) => {
                self.engine.handle_signal(
                    crate::engine::EngineSignal::JumpToOffset(target_offset),
                    cols,
                    rows,
                )?;
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        component.sync_local_cursor(self.engine.cursor_offset, fv, cols);
                    }
                }
            }
        }
        Ok(())
    }

    fn spawn_background_search(&mut self, query_str: String, load_offset: u64) {
        if let Err(e) = self.engine.start_search(
            query_str,
            load_offset,
            self.picker_config.match_limit,
            self.picker_config.search_chunk_size,
        ) {
            self.engine.grep_state.error = Some(e.to_string());
        } else {
            self.footer_state = FooterState::BackgroundSearch;
        }
        self.engine.is_dirty = true;
    }

    pub fn execute_deferred_task(&mut self, task: DeferredTask) -> crate::Result<()> {
        let (cols, rows) = if let Some(ref layout) = self.cached_layout {
            (layout.bytes_per_line, layout.visible_rows)
        } else {
            (16, 24)
        };

        match task {
            DeferredTask::LoadFile(path) => {
                self.open_file(path)?;
            }
            DeferredTask::LoadFileAtOffset(path, offset) => {
                self.engine.open_file_at_offset(path, offset)?;
                let hex_layer = AppLayer::Hex {
                    component: HexViewComponent::default(),
                };
                self.replace_base_layer(hex_layer);
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        component.sync_local_cursor(offset, fv, cols);
                    }
                }
            }
            DeferredTask::ScrollToTop => {
                self.handle_signal(AppSignal::JumpToOffset(0), cols, rows)?;
            }
            DeferredTask::ScrollToBottom => {
                self.handle_signal(AppSignal::JumpToOffset(u64::MAX), cols, rows)?;
            }
            DeferredTask::StartSearch { query, offset } => {
                self.spawn_background_search(query, offset);
            }
        }
        Ok(())
    }

    pub fn signal_will_reload(
        &self,
        signal: &AppSignal,
        cols: usize,
        _rows: usize,
    ) -> crate::Result<bool> {
        if let Some(ref file_view) = self.engine.file_view {
            match signal {
                AppSignal::RequestSlide(row_delta, _) => {
                    if cols == 0 {
                        Ok(false)
                    } else {
                        Ok(file_view.will_slide_reload(row_delta * cols as i64)?)
                    }
                }
                AppSignal::JumpToOffset(target_offset) => {
                    let target_offset = *target_offset;
                    if cols == 0 {
                        return Ok(false);
                    }
                    let file_size_val = file_view.file_size().unwrap_or(0);
                    if file_size_val == 0 {
                        return Ok(false);
                    }
                    let clamped_offset = target_offset.min(file_size_val.saturating_sub(1));
        let view_start = file_view.viewport_start_offset();
                    let view_end = file_view.buffer_offset() + file_view.data_end() as u64;

                    if clamped_offset < view_start {
                        let diff = view_start - clamped_offset;
                        let lines = diff.div_ceil(cols as u64);
                        Ok(file_view.will_slide_reload(-(lines as i64 * cols as i64))?)
                    } else if clamped_offset >= view_end {
                        let diff = clamped_offset - view_end + 1;
                        let lines = diff.div_ceil(cols as u64);
                        Ok(file_view.will_slide_reload(lines as i64 * cols as i64)?)
                    } else {
                        Ok(false)
                    }
                }
                _ => Ok(false),
            }
        } else {
            Ok(false)
        }
    }

    pub fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        let mut last_tick = std::time::Instant::now();
        let tick_rate = std::time::Duration::from_millis(layout_consts::ANIMATION_TICK_RATE_MS);

        while !self.exit {
            terminal.draw(|frame| self.render_view(frame))?;

            if let Some(task) = self.pending_task.take() {
                let is_search = matches!(task, DeferredTask::StartSearch { .. });
                self.execute_deferred_task(task)?;
                if !is_search {
                    self.footer_state = FooterState::Normal;
                }
                self.engine.is_dirty = true;
                continue;
            }

            self.check_key_timeout()?;

            if self.engine.poll_search_results() {
                self.footer_state = FooterState::Normal;
                if let Some(idx) = self.engine.grep_state.active_match_index {
                    if let Some(m) = self.engine.grep_state.matches.get(idx) {
                        let target_offset = m.start;
                        let (cols, rows) = if let Some(ref layout) = self.cached_layout {
                            (layout.bytes_per_line, layout.visible_rows)
                        } else {
                            (16, 24)
                        };
                        let _ = self.handle_signal(AppSignal::JumpToOffset(target_offset), cols, rows);
                    }
                }
            }

            let _ = self.handle_events()?;

            if last_tick.elapsed() >= tick_rate {
                for layer in &mut self.layers {
                    if let AppLayer::Welcome(welcome) = layer {
                        welcome.tick_animation();
                    }
                }
                last_tick = std::time::Instant::now();
            }

            std::thread::sleep(std::time::Duration::from_millis(
                layout_consts::IDLE_LOOP_SLEEP_MS,
            ));
        }
        Ok(())
    }

    fn render_view(&mut self, frame: &mut Frame) {
        let current_area = frame.area();

        if Some(current_area) != self.last_area {
            self.engine.is_dirty = true;
            self.last_area = Some(current_area);
            self.cached_layout = Some(MainView::calculate_layouts(current_area));
        }

        if let Some(ref layout) = self.cached_layout {
            let cols = layout.bytes_per_line;
            let rows = layout.visible_rows;
            self.engine.transform_active_view(cols, rows);
        }

        for layer in &mut self.layers {
            match layer {
                AppLayer::Welcome(welcome) => {
                    welcome.render(frame, &self.theme, &self.bindings);
                }
                AppLayer::Hex { .. } | AppLayer::PlainText { .. } => {
                    if let Some(ref layout) = self.cached_layout {
                        let view_widget = MainView {
                            theme: &self.theme,
                            bindings: &self.bindings,
                            layout,
                            engine: &self.engine,
                            footer_state: self.footer_state,
                            search_input: &self.search_input,
                        };
                        frame.render_widget(&view_widget, current_area);
                    }
                }
                AppLayer::FuzzyFinder(component) => {
                    component.render(frame, &self.theme, &self.picker_config);
                }
            }
        }
    }

    pub fn dispatch_action(&mut self, action: AppAction) -> crate::Result<()> {
        let cols = self
            .cached_layout
            .as_ref()
            .expect("Layout always initialized")
            .bytes_per_line;
        let rows = self
            .cached_layout
            .as_ref()
            .expect("Layout always initialized")
            .visible_rows;

        if self.footer_state == FooterState::CancelSearchPrompt {
            match action {
                AppAction::TypeChar('y') | AppAction::TypeChar('Y') => {
                    self.cancel_and_join_search();
                    self.footer_state = FooterState::Normal;
                    self.engine.is_dirty = true;
                    if let Some(pending) = self.pending_reload_action.take() {
                        self.dispatch_action(pending)?;
                    }
                    return Ok(());
                }
                AppAction::TypeChar('n') | AppAction::TypeChar('N') | AppAction::CancelSearch => {
                    self.pending_reload_action = None;
                    self.footer_state = if self.engine.grep_state.is_searching {
                        FooterState::BackgroundSearch
                    } else {
                        FooterState::Normal
                    };
                    self.engine.is_dirty = true;
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }

        if action == AppAction::Quit {
            self.cancel_and_join_search();
            self.exit = true;
            return Ok(());
        }

        if self.footer_state == FooterState::SearchPrompt {
            match action {
                AppAction::TypeChar(c) => {
                    self.search_input.push(c);
                    self.engine.is_dirty = true;
                    return Ok(());
                }
                AppAction::Backspace => {
                    self.search_input.pop();
                    self.engine.is_dirty = true;
                    return Ok(());
                }
                AppAction::CancelSearch => {
                    self.footer_state = FooterState::Normal;
                    self.input_mode = InputMode::Normal;
                    self.engine.is_dirty = true;
                    return Ok(());
                }
                AppAction::ConfirmSelection => {
                    self.footer_state = FooterState::Normal;
                    self.input_mode = InputMode::Normal;
                    self.engine.is_dirty = true;

                    if !self.search_input.is_empty() {
                        let active_cursor_offset = self.engine.cursor_offset;
                        self.pending_task = Some(DeferredTask::StartSearch {
                            query: self.search_input.clone(),
                            offset: active_cursor_offset,
                        });
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        let viewport_bytes_len = self
            .engine
            .file_view
            .as_ref()
            .map(|fv| fv.active_bytes_len())
            .unwrap_or(0);

        let mut signals = Vec::new();

        {
            let mut ctx = AppContext {
                cols,
                rows,
                viewport_bytes_len,
                input_mode: &mut self.input_mode,
                signals: &mut signals,
            };

            let mut consumed = false;
            for idx in (0..self.layers.len()).rev() {
                let layer = &mut self.layers[idx];
                match layer {
                    AppLayer::Welcome(welcome) => {
                        consumed = welcome.handle_action(&action, &mut ctx)?;
                    }
                    AppLayer::Hex { component, .. } => {
                        consumed = component.handle_action(&action, &mut ctx)?;
                    }
                    AppLayer::PlainText { component, .. } => {
                        consumed = component.handle_action(&action, &mut ctx)?;
                    }
                    AppLayer::FuzzyFinder(component) => {
                        consumed = component.handle_action(&action, &mut ctx)?;
                    }
                }
                if consumed {
                    break;
                }
            }

            if consumed {
                if let Some(AppLayer::Hex { component }) = self.layers.first_mut() {
                    if let Some(ref fv) = self.engine.file_view {
                        let view_start = fv.viewport_start_offset();
                        self.engine.cursor_offset =
                            view_start + (component.local_row * cols + component.local_col) as u64;
                    }
                }
            }

            if !consumed {
                match action {
                    AppAction::ToggleFuzzyFinder => {
                        let has_picker = self
                            .layers
                            .iter()
                            .any(|l| matches!(l, AppLayer::FuzzyFinder(_)));
                        if has_picker {
                            signals.push(AppSignal::PopLayer);
                        } else {
                            let mut finder = crate::picker::PickerComponent::new_file_search(
                                self.engine.shared_picker.clone(),
                                &self.picker_config,
                            );
                            finder.active = true;
                            finder.update_search();
                            finder.update_preview(cols);
                            signals.push(AppSignal::PushLayer(AppLayer::FuzzyFinder(Box::new(finder))));
                        }
                    }
                    AppAction::ToggleMatchesPicker => {
                        let has_picker = self
                            .layers
                            .iter()
                            .any(|l| matches!(l, AppLayer::FuzzyFinder(_)));
                        if has_picker {
                            signals.push(AppSignal::PopLayer);
                        } else {
                            let picker = crate::picker::PickerComponent::new_grep_matches(
                                self.engine.grep_state.matches.clone(),
                                self.engine.grep_state.query.clone(),
                                self.engine.grep_state.has_more_backward,
                                self.engine.grep_state.has_more_forward,
                                &self.picker_config,
                            );
                            signals.push(AppSignal::PushLayer(AppLayer::FuzzyFinder(Box::new(picker))));
                        }
                    }
                    AppAction::Search => {
                        self.footer_state = FooterState::SearchPrompt;
                        self.search_input.clear();
                        self.input_mode = InputMode::Insert;
                        self.engine.is_dirty = true;
                    }
                    AppAction::CancelSearch => {
                        self.engine.cancel_and_join_search();
                        self.engine.grep_state.matches.clear();
                        self.engine.grep_state.active_match_index = None;
                        self.engine.grep_state.query.clear();
                        self.footer_state = FooterState::Normal;
                        self.engine.is_dirty = true;
                    }
                    AppAction::NextMatch | AppAction::PrevMatch => {
                        let active_cursor_offset = self.engine.cursor_offset;

                        if !self.engine.grep_state.matches.is_empty() {
                            let current_idx = self.engine.grep_state.active_match_index.unwrap_or(0);
                            let mut next_idx = current_idx;
                            let mut should_trigger_load = false;
                            let mut load_offset = active_cursor_offset;

                            if action == AppAction::NextMatch {
                                if current_idx + 1 >= self.engine.grep_state.matches.len() {
                                    if self.engine.grep_state.has_more_forward {
                                        should_trigger_load = true;
                                        load_offset = self
                                            .engine
                                            .grep_state
                                            .matches
                                            .last()
                                            .map(|m| m.end)
                                            .unwrap_or(active_cursor_offset);
                                    } else {
                                        next_idx = 0;
                                    }
                                } else {
                                    next_idx = current_idx + 1;
                                }
                            } else {
                                if current_idx == 0 {
                                    if self.engine.grep_state.has_more_backward {
                                        should_trigger_load = true;
                                        load_offset = self
                                            .engine
                                            .grep_state
                                            .matches
                                            .first()
                                            .map(|m| m.start)
                                            .unwrap_or(active_cursor_offset);
                                    } else {
                                        next_idx = self.engine.grep_state.matches.len() - 1;
                                    }
                                } else {
                                    next_idx = current_idx - 1;
                                }
                            }

                            if should_trigger_load {
                                self.pending_task = Some(DeferredTask::StartSearch {
                                    query: self.engine.grep_state.query.clone(),
                                    offset: load_offset,
                                });
                            } else {
                                self.engine.grep_state.active_match_index = Some(next_idx);
                                let target_offset = self.engine.grep_state.matches[next_idx].start;
                                signals.push(AppSignal::JumpToOffset(target_offset));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut reload_triggered = false;
        if self.engine.grep_state.is_searching {
            for sig in &signals {
                if self.signal_will_reload(sig, cols, rows)? {
                    reload_triggered = true;
                    break;
                }
            }
        }

        if reload_triggered {
            self.pending_reload_action = Some(action);
            self.footer_state = FooterState::CancelSearchPrompt;
            self.engine.is_dirty = true;
            return Ok(());
        }

        for signal in signals {
            self.handle_signal(signal, cols, rows)?;
        }

        Ok(())
    }

    pub fn check_key_timeout(&mut self) -> crate::Result<()> {
        if let Some(last_time) = self.last_key_time
            && last_time.elapsed()
                >= std::time::Duration::from_millis(layout_consts::MULTI_KEY_TIMEOUT_MS)
        {
            if let Some(action) = self.ambiguous_fallback.take() {
                self.dispatch_action(action)?;
            }
            self.sequence_accumulator.clear();
            self.last_key_time = None;
        }
        Ok(())
    }

    fn handle_events(&mut self) -> Result<Option<Event>> {
        if !crossterm::event::poll(std::time::Duration::from_millis(
            layout_consts::EVENT_POLL_TIMEOUT_MS,
        ))? {
            return Ok(None);
        }
        let event = event::read()?;
        match event {
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                let (code, mods) = KeyBindings::normalize_key_event(key_event.code, key_event.modifiers);

                let input_mode = if self.footer_state == FooterState::SearchPrompt {
                    InputMode::Insert
                } else {
                    self.layers
                        .last()
                        .map(|l| l.input_mode())
                        .unwrap_or(InputMode::Normal)
                };

                self.sequence_accumulator.push((code, mods));
                self.last_key_time = Some(std::time::Instant::now());

                let res = self
                    .bindings
                    .resolve_sequence(input_mode, &self.sequence_accumulator);

                match res {
                    SequenceResult::Complete(action) => {
                        self.dispatch_action(action)?;
                        self.sequence_accumulator.clear();
                        self.ambiguous_fallback = None;
                        self.last_key_time = None;
                    }
                    SequenceResult::Ambiguous(action) => {
                        self.ambiguous_fallback = Some(action);
                    }
                    SequenceResult::Pending => {}
                    SequenceResult::NoMatch => {
                        if let Some(fallback_action) = self.ambiguous_fallback.take() {
                            self.dispatch_action(fallback_action)?;
                        }

                        self.sequence_accumulator.clear();
                        self.ambiguous_fallback = None;
                        self.last_key_time = None;

                        self.sequence_accumulator.push((code, mods));
                        let re_res = self
                            .bindings
                            .resolve_sequence(input_mode, &self.sequence_accumulator);
                        match re_res {
                            SequenceResult::Complete(action) => {
                                self.dispatch_action(action)?;
                                self.sequence_accumulator.clear();
                            }
                            SequenceResult::Ambiguous(action) => {
                                self.ambiguous_fallback = Some(action);
                                self.last_key_time = Some(std::time::Instant::now());
                            }
                            SequenceResult::Pending => {
                                self.last_key_time = Some(std::time::Instant::now());
                            }
                            SequenceResult::NoMatch => {
                                self.sequence_accumulator.clear();
                            }
                        }
                    }
                }
                Ok(None)
            }
            Event::Resize(cols, rows) => {
                self.engine.is_dirty = true;
                Ok(Some(Event::Resize(cols, rows)))
            }
            event => Ok(Some(event)),
        }
    }
}

impl<'a> MainView<'a> {
    fn render_status_line<'b>(
        &self,
        left_block: &'b str,
        left_sub: &'b str,
        right_str: &'b str,
        footer_width: usize,
    ) -> Line<'b> {
        match self.footer_state {
            FooterState::SearchPrompt => Line::from(vec![
                Span::styled(" SEARCH: ", self.theme.title.bold().reversed()),
                Span::styled(format!(" /{}█", self.search_input), self.theme.title),
            ]),
            FooterState::BackgroundSearch => {
                let status_label = " [SEARCHING...] ";
                let used_width =
                    left_block.len() + left_sub.len() + right_str.len() + status_label.len();
                let padding_str = " ".repeat(footer_width.saturating_sub(used_width));
                Line::from(vec![
                    Span::styled(left_block, self.theme.title.bold().reversed()),
                    Span::styled(left_sub, self.theme.title),
                    Span::styled(status_label, self.theme.style_control.bold().reversed()),
                    Span::styled(padding_str, self.theme.title),
                    Span::styled(right_str, self.theme.title),
                ])
            }
            FooterState::LoadingBlock => {
                let status_label = " [LOADING BLOCK...] ";
                let used_width =
                    left_block.len() + left_sub.len() + right_str.len() + status_label.len();
                let padding_str = " ".repeat(footer_width.saturating_sub(used_width));
                Line::from(vec![
                    Span::styled(left_block, self.theme.title.bold().reversed()),
                    Span::styled(left_sub, self.theme.title),
                    Span::styled(status_label, self.theme.style_digit.bold().reversed()),
                    Span::styled(padding_str, self.theme.title),
                    Span::styled(right_str, self.theme.title),
                ])
            }
            FooterState::CancelSearchPrompt => Line::from(vec![
                Span::styled(
                    " SEARCH ACTIVE ",
                    self.theme.style_control.bold().reversed(),
                ),
                Span::styled(
                    " Active search running. Load new section and cancel search? (Y/N) ",
                    self.theme.title.bold(),
                ),
            ]),
            FooterState::Normal => {
                let used_width = left_block.len() + left_sub.len() + right_str.len();
                let padding_str = " ".repeat(footer_width.saturating_sub(used_width));
                Line::from(vec![
                    Span::styled(left_block, self.theme.title.bold().reversed()),
                    Span::styled(left_sub, self.theme.title),
                    Span::styled(padding_str, self.theme.title),
                    Span::styled(right_str, self.theme.title),
                ])
            }
        }
    }

    fn calculate_layouts(area: Rect) -> LayoutSections {
        use layout_consts::*;

        assert!(HEX_VIEW_SECTION_WIDTH_CHAR.is_multiple_of(2));

        let total_width = area.width;
        let _total_height = area.height;

        let all_data_size = total_width.saturating_sub(ADDRESS_WIDTH_CHAR);

        let data_col_size = all_data_size / GRID_DIVISION_FACTOR;

        let potential_hex_data_col_size =
            (data_col_size * HEX_COL_WIDTH_FACTOR).saturating_sub(BORDER_CHARS_COUNT);

        let mut hex_section_count = potential_hex_data_col_size / HEX_VIEW_SECTION_WIDTH_CHAR;
        let mut hex_separator_count = hex_section_count.saturating_sub(1);
        let mut hex_section_rem = potential_hex_data_col_size % HEX_VIEW_SECTION_WIDTH_CHAR;

        while hex_section_rem < hex_separator_count * HEX_VIEW_SEPARATOR_WIDTH_CHAR {
            hex_section_count -= 1;
            hex_separator_count -= 1;
            hex_section_rem += HEX_VIEW_SECTION_WIDTH_CHAR + 1;
        }

        let hex_data_col_size = hex_section_count * HEX_VIEW_SECTION_WIDTH_CHAR;
        let str_data_col_size = hex_data_col_size / BYTES_PER_CHAR_FACTOR;
        let hex_data_and_decoration_col_size = hex_data_col_size
            + (hex_separator_count * HEX_VIEW_SEPARATOR_WIDTH_CHAR)
            + BORDER_CHARS_COUNT;

        let root_layout = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints(vec![
                Constraint::Length(HEADER_HEIGHT_LINES),
                Constraint::Min(1),
                Constraint::Length(FOOTER_HEIGHT_LINES),
            ])
            .split(area);

        let data_layout = Layout::default()
            .direction(ratatui::layout::Direction::Horizontal)
            .constraints(vec![
                Constraint::Length(ADDRESS_WIDTH_CHAR),
                Constraint::Length(hex_data_and_decoration_col_size),
                Constraint::Length(str_data_col_size),
            ])
            .split(root_layout[1]);

        LayoutSections {
            header: root_layout[0],
            address: data_layout[0],
            hex_view: data_layout[1],
            str_view: data_layout[2],
            footer: root_layout[2],
            bytes_per_line: (hex_data_col_size.saturating_div(CHARS_PER_HEX_BYTE) as usize)
                .max(layout_consts::MIN_BYTES_PER_LINE),
            visible_rows: (data_layout[1].height)
                .saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD)
                as usize,
        }
    }
}

impl<'a> Widget for &MainView<'a> {
    fn render(self, _area: Rect, buf: &mut Buffer) {
        let cursor_offset = self.engine.cursor_offset;
        let file_view = match self.engine.file_view {
            Some(ref fv) => fv,
            None => return,
        };
        let file_path = self.engine.file_path.as_deref().unwrap_or(std::path::Path::new(""));

        // Title Bar
        let title = Line::from(format!("{}", file_path.display()).bold());
        title
            .centered()
            .style(self.theme.title)
            .render(self.layout.header, buf);

        // Responsive Status/Footer Line
        let footer_width = self.layout.footer.width as usize;
        let file_size_val = file_view.file_size().unwrap_or(0);

        let view_start = file_view.viewport_start_offset();
        let view_end = file_view.buffer_offset() + file_view.data_end() as u64;
        let buf_start = file_view.buffer_offset();
        let buf_loaded = file_view.buffer_loaded_size() as u64;
        let buf_capacity = file_view.buffer_capacity() as u64;

        let percentage = if file_size_val > 0 {
            (view_end as f64 / file_size_val as f64 * 100.0).min(100.0) as u32
        } else {
            0
        };

        let quit_key_raw = self.bindings.get_shortcut_string(AppAction::Quit);
        let quit_key = if quit_key_raw.starts_with('<') {
            quit_key_raw
        } else {
            format!("<{}>", quit_key_raw)
        };
        let left_block = format!(" {} ", AppAction::Quit.description().to_uppercase());
        let mut left_sub = format!(" {} │ ", quit_key);
        let grep_state = &self.engine.grep_state;
        if let Some(ref err) = grep_state.error {
            left_sub.push_str(&format!("Search: [Error: {}] │ ", err));
        } else if !grep_state.query.is_empty() {
            if grep_state.matches.is_empty() {
                left_sub.push_str(&format!(
                    "Search: /{} [no matches] │ ",
                    grep_state.query
                ));
            } else {
                let idx = grep_state
                    .active_match_index
                    .map(|i| i + 1)
                    .unwrap_or(layout_consts::FIRST_MATCH_INDEX);
                let total = grep_state.matches.len();
                let plus = if grep_state.has_more_forward {
                    "+"
                } else {
                    ""
                };
                left_sub.push_str(&format!(
                    "Search: /{} [{}/{}{}] │ ",
                    grep_state.query, idx, total, plus
                ));
            }
        }

        let right_str = if footer_width >= layout_consts::LARGE_LAYOUT_BREAKPOINT as usize {
            format!(
                "View: 0x{:08x}-0x{:08x} │ Buf: {}/{} @ 0x{:08x} │ {} ({}%)  ",
                view_start,
                view_end,
                crate::buffered_file::size::format_size(buf_loaded),
                crate::buffered_file::size::format_size(buf_capacity),
                buf_start,
                crate::buffered_file::size::format_size(file_size_val),
                percentage
            )
        } else if footer_width >= layout_consts::MEDIUM_LAYOUT_BREAKPOINT as usize {
            format!(
                "0x{:08x}-0x{:08x} │ {} ({}%)  ",
                view_start,
                view_end,
                crate::buffered_file::size::format_size(file_size_val),
                percentage
            )
        } else {
            format!("{}%  ", percentage)
        };

        let status_line = self.render_status_line(&left_block, &left_sub, &right_str, footer_width);
        status_line.render(self.layout.footer, buf);

        // Core Block Structs
        let data_area = Rect {
            x: self.layout.header.x,
            y: self.layout.header.y + self.layout.header.height,
            width: self.layout.header.width,
            height: self.layout.footer.y - (self.layout.header.y + self.layout.header.height),
        };

        let transformer_panes = self.engine.transformer.panes();
        let constraints: Vec<Constraint> = transformer_panes.iter()
            .map(|pane| pane_width_to_constraint(pane.suggested_width))
            .collect();

        let column_rects = Layout::default()
            .direction(ratatui::layout::Direction::Horizontal)
            .constraints(constraints)
            .split(data_area);

        let max_draw_rows = self.layout.visible_rows.min(
            column_rects.iter()
                .map(|r| r.height.saturating_sub(2) as usize)
                .min()
                .unwrap_or(0)
        );

        for pane_idx in 0..transformer_panes.len() {
            let pane = &transformer_panes[pane_idx];
            let col_rect = column_rects[pane_idx];

            let block = Block::bordered()
                .title(pane.header)
                .border_set(border::THICK)
                .border_style(self.theme.title);

            let inner_rect = block.inner(col_rect);
            block.render(col_rect, buf);

            for line_idx in 0..max_draw_rows {
                if let Some(line_str) = self.engine.active_pane_line(pane_idx, line_idx) {
                    let y = inner_rect.y + line_idx as u16;
                    let line_cols = self.layout.bytes_per_line;
                    let row_start_offset = file_view.row_start_offset(line_idx, line_cols);

                    if pane.id == "address" || pane.id == "line_num" {
                        let truncated = &line_str[..line_str.len().min(inner_rect.width as usize)];
                        buf.set_string(inner_rect.x, y, truncated, self.theme.address);
                    } else if pane.id == "hex" {
                        let mut local_x = inner_rect.x;
                        for byte_idx in 0..line_cols {
                            if byte_idx > 0 && byte_idx % layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize == 0 {
                                let sep_str = layout_consts::HEX_SECTION_SEPARATOR;
                                let sep_w = sep_str.chars().count() as u16;
                                if (local_x - inner_rect.x + sep_w) <= inner_rect.width {
                                    buf.set_string(local_x, y, sep_str, self.theme.separator);
                                    local_x += sep_w;
                                }
                            }

                            if byte_idx * 2 + 2 <= line_str.len() {
                                let byte_digits = &line_str[byte_idx * 2..byte_idx * 2 + 2];
                                if let Ok(byte_val) = u8::from_str_radix(byte_digits, crate::config::HEX_RADIX) {
                                    let category = classify_byte(byte_val);
                                    let mut style = self.theme.get_style(category);

                                    let byte_file_offset = row_start_offset + byte_idx as u64;
                                    let mut in_match = false;
                                    let mut is_active_match = false;

                                    if let Some(active_idx) = grep_state.active_match_index
                                        && let Some(active_match) = grep_state.matches.get(active_idx)
                                        && byte_file_offset >= active_match.start
                                        && byte_file_offset < active_match.end
                                    {
                                        is_active_match = true;
                                    }

                                    if !is_active_match {
                                        in_match = grep_state.matches.iter().any(|m| {
                                            byte_file_offset >= m.start && byte_file_offset < m.end
                                        });
                                    }

                                    if is_active_match {
                                        style = self.theme.inc_search;
                                    } else if in_match {
                                        style = self.theme.search;
                                    }

                                    if byte_file_offset == cursor_offset {
                                        style = style.reversed().bold();
                                    }

                                    if (local_x - inner_rect.x + 2) <= inner_rect.width {
                                        buf.set_string(local_x, y, byte_digits, style);
                                        local_x += 2;
                                    }
                                }
                            }
                        }
                    } else if pane.id == "symbol" || pane.id == "content" {
                        let mut local_x = inner_rect.x;
                        let mut char_idx_in_line = 0;
                        for ch in line_str.chars() {
                            if (local_x - inner_rect.x) >= inner_rect.width {
                                break;
                            }

                            let mut b = [0; 4];
                            let ch_str: &str = ch.encode_utf8(&mut b);

                            let mut style = if ch_str == special_chars::CONTINUATION {
                                self.theme.style_continuation
                            } else if ch_str == special_chars::NULL {
                                self.theme.style_null
                            } else if ch_str == special_chars::OTHER {
                                self.theme.style_other
                            } else if ch_str == special_chars::NEWLINE
                                || ch_str == special_chars::CR
                                || ch_str == special_chars::TAB
                                || ch_str == special_chars::SPACE
                                || ch_str == special_chars::DEL
                                || special_chars::CONTROL_PICTURES.contains(&ch_str)
                            {
                                self.theme.style_control
                            } else if ch.is_ascii_digit() {
                                self.theme.style_digit
                            } else if ch.is_ascii_graphic() {
                                self.theme.style_printable
                            } else {
                                self.theme.style_printable
                            };

                            let char_file_offset = row_start_offset + char_idx_in_line as u64;
                            let mut in_match = false;
                            let mut is_active_match = false;

                            if let Some(active_idx) = grep_state.active_match_index
                                && let Some(active_match) = grep_state.matches.get(active_idx)
                                && char_file_offset >= active_match.start
                                && char_file_offset < active_match.end
                            {
                                is_active_match = true;
                            }

                            if !is_active_match {
                                in_match = grep_state
                                    .matches
                                    .iter()
                                    .any(|m| char_file_offset >= m.start && char_file_offset < m.end);
                            }

                            if is_active_match {
                                style = self.theme.inc_search;
                            } else if in_match {
                                style = self.theme.search;
                            }

                            if pane.id == "symbol" && char_file_offset == cursor_offset {
                                style = style.reversed().bold();
                            }

                            buf.set_string(local_x, y, ch_str, style);
                            local_x += 1;
                            char_idx_in_line += 1;
                        }
                    }
                }
            }
        }
    }
}

impl Widget for &UIApp {
    fn render(self, _area: Rect, _buf: &mut Buffer) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PickerConfig;
    use std::io::Write;

    #[test]
    fn test_pane_width_to_constraint_fixed_maps_to_length() {
        let c =
            pane_width_to_constraint(PaneWidth::Fixed(layout_consts::ADDRESS_WIDTH_CHAR as usize));
        assert_eq!(c, Constraint::Length(layout_consts::ADDRESS_WIDTH_CHAR));
    }

    #[test]
    fn test_pane_width_to_constraint_fixed_saturates_u16() {
        let c = pane_width_to_constraint(PaneWidth::Fixed(usize::MAX));
        assert_eq!(c, Constraint::Length(u16::MAX));
    }

    #[test]
    fn test_pane_width_to_constraint_proportional_maps_to_fill() {
        assert_eq!(
            pane_width_to_constraint(PaneWidth::Proportional(2)),
            Constraint::Fill(2)
        );
        assert_eq!(
            pane_width_to_constraint(PaneWidth::Proportional(1)),
            Constraint::Fill(1)
        );
    }

    #[test]
    fn test_layout_consts_resident_and_visible() {
        let chars_per_hex_byte = std::hint::black_box(layout_consts::CHARS_PER_HEX_BYTE);
        let address_width = std::hint::black_box(layout_consts::ADDRESS_WIDTH_CHAR);
        let bytes_per_char_factor = std::hint::black_box(layout_consts::BYTES_PER_CHAR_FACTOR);
        let hex_byte_str_stride = std::hint::black_box(layout_consts::HEX_BYTE_STR_STRIDE);
        assert_eq!(chars_per_hex_byte, 2);
        assert_eq!(address_width, 33);
        assert_eq!(bytes_per_char_factor, 2);
        assert_eq!(hex_byte_str_stride, 2);
    }

    #[test]
    fn test_ui_app_init() {
        let picker_config = PickerConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));
        assert_eq!(app.engine.retained_capacity, 1024);
        assert_eq!(app.get_cursor_offset(), 0);
    }

    #[test]
    fn test_app_context_input_mode_mutation() {
        let mut input_mode = InputMode::Normal;
        let mut signals = Vec::new();
        {
            let ctx = AppContext {
                cols: 80,
                rows: 24,
                viewport_bytes_len: 0,
                input_mode: &mut input_mode,
                signals: &mut signals,
            };
            *ctx.input_mode = InputMode::Insert;
        }
        assert_eq!(input_mode, InputMode::Insert);
    }

    #[test]
    fn test_ui_app_open_file() {
        let picker_config = PickerConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));

        let path = std::env::temp_dir().join("test_ui_app_open_file.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Hello Hexing Unit!").unwrap();
        }

        app.open_file(path.clone()).unwrap();

        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));
        assert_eq!(app.get_cursor_offset(), 0);
        assert_eq!(app.is_dirty(), true);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_accumulator_no_match_fallback_reevaluation() {
        let path = std::env::temp_dir().join("test_ui_reevaluation.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(
                b"Some text for moving around! This has a lot more bytes to test navigation down.",
            )
            .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));
        app.cached_layout = Some(LayoutSections {
            header: Rect::default(),
            address: Rect::default(),
            hex_view: Rect::default(),
            str_view: Rect::default(),
            footer: Rect::default(),
            bytes_per_line: 16,
            visible_rows: 10,
        });

        app.engine.cursor_offset = 16;
        app.handle_signal(AppSignal::JumpToOffset(16), 16, 24).unwrap();

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.bindings.mappings.insert(
            (InputMode::Normal, vec![j_key, j_key]),
            AppAction::ToggleViewMode,
        );

        app.sequence_accumulator
            .push((KeyCode::Char('j'), KeyModifiers::NONE));
        app.last_key_time = Some(std::time::Instant::now());

        let input_mode = app
            .layers
            .last()
            .map(|l| l.input_mode())
            .unwrap_or(InputMode::Normal);
        let res = app
            .bindings
            .resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(
            res,
            crate::config::SequenceResult::Ambiguous(AppAction::MoveCursorDown)
        );
        app.ambiguous_fallback = Some(AppAction::MoveCursorDown);

        app.sequence_accumulator
            .push((KeyCode::Char('k'), KeyModifiers::NONE));
        let res_jk = app
            .bindings
            .resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(res_jk, crate::config::SequenceResult::NoMatch);

        if let Some(fb) = app.ambiguous_fallback.take() {
            app.dispatch_action(fb).unwrap();
        }
        assert_eq!(app.get_cursor_offset(), 16 + 16);

        app.sequence_accumulator.clear();

        app.sequence_accumulator
            .push((KeyCode::Char('k'), KeyModifiers::NONE));
        let re_res = app
            .bindings
            .resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(
            re_res,
            crate::config::SequenceResult::Complete(AppAction::MoveCursorUp)
        );

        if let crate::config::SequenceResult::Complete(action) = re_res {
            app.dispatch_action(action).unwrap();
            app.sequence_accumulator.clear();
        }
        assert_eq!(app.get_cursor_offset(), 16);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_key_timeout_fallback_execution() {
        let path = std::env::temp_dir().join("test_ui_timeout.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(
                b"Some text for moving around! This has a lot more bytes to test navigation down.",
            )
            .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));
        app.cached_layout = Some(LayoutSections {
            header: Rect::default(),
            address: Rect::default(),
            hex_view: Rect::default(),
            str_view: Rect::default(),
            footer: Rect::default(),
            bytes_per_line: 16,
            visible_rows: 10,
        });

        app.engine.cursor_offset = 16;
        app.handle_signal(AppSignal::JumpToOffset(16), 16, 24).unwrap();

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.bindings.mappings.insert(
            (InputMode::Normal, vec![j_key, j_key]),
            AppAction::ToggleViewMode,
        );

        app.sequence_accumulator
            .push((KeyCode::Char('j'), KeyModifiers::NONE));
        app.ambiguous_fallback = Some(AppAction::MoveCursorDown);

        app.last_key_time = Some(
            std::time::Instant::now()
                - std::time::Duration::from_millis(layout_consts::MULTI_KEY_TIMEOUT_MS + 100),
        );

        app.check_key_timeout().unwrap();

        assert_eq!(app.get_cursor_offset(), 16 + 16);
        assert!(app.sequence_accumulator.is_empty());
        assert!(app.ambiguous_fallback.is_none());
        assert!(app.last_key_time.is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_replace_base_layer_signal() {
        let picker_config = PickerConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        let path = std::env::temp_dir().join("test_replace_base.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Replace base testing").unwrap();
        }

        app.open_file(path.clone()).unwrap();

        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        assert!(matches!(app.layers[0], AppLayer::PlainText { .. }));

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_background_signal_and_navigation() {
        let path = std::env::temp_dir().join("test_ui_search_navigation.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"test error info... other error details")
                .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));

        app.dispatch_action(AppAction::Search).unwrap();
        assert_eq!(app.footer_state, FooterState::SearchPrompt);
        assert_eq!(app.search_input, "");

        app.dispatch_action(AppAction::TypeChar('e')).unwrap();
        app.dispatch_action(AppAction::TypeChar('r')).unwrap();
        app.dispatch_action(AppAction::TypeChar('r')).unwrap();
        app.dispatch_action(AppAction::TypeChar('o')).unwrap();
        app.dispatch_action(AppAction::TypeChar('r')).unwrap();
        assert_eq!(app.search_input, "error");

        app.dispatch_action(AppAction::Backspace).unwrap();
        assert_eq!(app.search_input, "erro");

        app.dispatch_action(AppAction::TypeChar('r')).unwrap();
        assert_eq!(app.search_input, "error");

        app.dispatch_action(AppAction::ConfirmSelection).unwrap();
        if let Some(task) = app.pending_task.take() {
            app.execute_deferred_task(task).unwrap();
        }
        assert_eq!(app.footer_state, FooterState::BackgroundSearch);
        assert!(app.engine.grep_receiver.is_some());
        assert!(app.engine.grep_state.is_searching);

        let rx = app.engine.grep_receiver.take().unwrap();
        let res = rx.recv().unwrap().unwrap();
        let matches = res.matches;
        let has_more_backward = res.has_more_backward;
        let has_more_forward = res.has_more_forward;

        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].start, 5);
        assert_eq!(matches[1].start, 25);

        let (tx, rx_mock) = std::sync::mpsc::channel();
        tx.send(Ok(crate::search::GrepSearchResult {
            query: "error".to_string(),
            matches,
            active_match_index: None,
            has_more_forward,
            has_more_backward,
        }))
        .unwrap();
        app.engine.grep_receiver = Some(rx_mock);

        if app.engine.poll_search_results() {
            app.footer_state = FooterState::Normal;
            let cursor_offset = app.get_cursor_offset();
            let mut min_diff = u64::MAX;
            let mut active_match_index = None;
            for (idx, m) in app.engine.grep_state.matches.iter().enumerate() {
                let diff = m.start.abs_diff(cursor_offset);
                if diff < min_diff {
                    min_diff = diff;
                    active_match_index = Some(idx);
                }
            }
            app.engine.grep_state.active_match_index = active_match_index;
            if let Some(idx) = active_match_index {
                let target_offset = app.engine.grep_state.matches[idx].start;
                app.handle_signal(AppSignal::JumpToOffset(target_offset), 16, 24).unwrap();
            }
        }
        app.engine.grep_receiver = None;

        assert_eq!(app.get_cursor_offset(), 5);
        assert_eq!(app.engine.grep_state.active_match_index, Some(0));

        app.dispatch_action(AppAction::NextMatch).unwrap();
        assert_eq!(app.engine.grep_state.active_match_index, Some(1));
        assert_eq!(app.get_cursor_offset(), 25);

        app.dispatch_action(AppAction::NextMatch).unwrap();
        assert_eq!(app.engine.grep_state.active_match_index, Some(0));
        assert_eq!(app.get_cursor_offset(), 5);

        app.dispatch_action(AppAction::PrevMatch).unwrap();
        assert_eq!(app.engine.grep_state.active_match_index, Some(1));
        assert_eq!(app.get_cursor_offset(), 25);

        app.dispatch_action(AppAction::CancelSearch).unwrap();
        assert!(app.engine.grep_state.matches.is_empty());
        assert!(app.engine.grep_state.active_match_index.is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_cancel_search_warning_prompt_and_free_movement() {
        let path = std::env::temp_dir().join("test_ui_cancel_prompt.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"abcdefghijklmnopqrstuvwxyz").unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 10);
        engine.open_file(&path).unwrap();

        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));
        app.engine.transform_active_view(16, 24);

        app.engine.grep_state.is_searching = true;
        app.footer_state = FooterState::BackgroundSearch;

        let token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        app.engine.grep_state.cancel_token = Some(token);
        let handle = std::thread::spawn(|| {});
        app.engine.grep_thread = Some(handle);

        app.dispatch_action(AppAction::MoveCursorRight).unwrap();
        assert!(app.engine.grep_state.is_searching);
        assert_eq!(app.footer_state, FooterState::BackgroundSearch);

        app.dispatch_action(AppAction::ScrollToBottom).unwrap();
        assert_eq!(app.footer_state, FooterState::CancelSearchPrompt);
        assert!(app.pending_reload_action.is_some());
        assert_eq!(
            app.pending_reload_action.unwrap(),
            AppAction::ScrollToBottom
        );

        app.dispatch_action(AppAction::TypeChar('n')).unwrap();
        assert_eq!(app.footer_state, FooterState::BackgroundSearch);
        assert!(app.pending_reload_action.is_none());

        app.dispatch_action(AppAction::ScrollToBottom).unwrap();
        assert_eq!(app.footer_state, FooterState::CancelSearchPrompt);

        app.dispatch_action(AppAction::TypeChar('y')).unwrap();
        assert_eq!(app.footer_state, FooterState::Normal);
        assert!(!app.engine.grep_state.is_searching);
        assert!(app.engine.grep_thread.is_none());
        assert!(app.pending_reload_action.is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_decoupled_viewport_sliding_navigation() {
        let path = std::env::temp_dir().join("test_decoupled_nav.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"abcdefghijklmnopqrstuvwxyz0123456789ABCDEF")
                .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(engine, picker_config, Rect::new(0, 0, 80, 24));

        app.cached_layout = Some(LayoutSections {
            header: Rect::default(),
            address: Rect::default(),
            hex_view: Rect::default(),
            str_view: Rect::default(),
            footer: Rect::default(),
            bytes_per_line: 8,
            visible_rows: 4,
        });

        assert_eq!(app.get_cursor_offset(), 0);

        let cursor_offset = app.get_cursor_offset();
        if let AppLayer::Hex { component } = &mut app.layers[0] {
            if let Some(ref mut fv) = app.engine.file_view {
                fv.resize(8, 4);
                component.sync_local_cursor(cursor_offset, fv, 8);
                assert_eq!(component.local_row, 0);
                assert_eq!(component.local_col, 0);
            }
        }

        app.dispatch_action(AppAction::MoveCursorRight).unwrap();
        assert_eq!(app.get_cursor_offset(), 1);
        if let AppLayer::Hex { component } = &app.layers[0] {
            assert_eq!(component.local_row, 0);
            assert_eq!(component.local_col, 1);
        }

        app.dispatch_action(AppAction::MoveCursorDown).unwrap();
        assert_eq!(app.get_cursor_offset(), 9);
        if let AppLayer::Hex { component } = &app.layers[0] {
            assert_eq!(component.local_row, 1);
            assert_eq!(component.local_col, 1);
        }

        app.handle_signal(AppSignal::JumpToOffset(31), 8, 4).unwrap();
        assert_eq!(app.get_cursor_offset(), 31);
        if let AppLayer::Hex { component } = &app.layers[0] {
            assert_eq!(component.local_row, 3);
            assert_eq!(component.local_col, 7);
        }

        app.dispatch_action(AppAction::MoveCursorRight).unwrap();

        let _ = std::fs::remove_file(&path);
    }
}
