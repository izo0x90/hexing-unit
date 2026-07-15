use std::io::Result;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Widget},
};

use crate::buffered_file::BufferedFileView;
use crate::welcome::WelcomeComponent;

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
    pub const HEX_SECTION_SEPARATOR: &'static str = "-";
}

use crate::buffered_file::{classify_byte, special_chars};

use crate::config::{AppAction, KeyBindings, PickerConfig, Theme, InputMode, SequenceResult};

pub enum AppLayer {
    Welcome(WelcomeComponent),
    Hex {
        component: HexViewComponent,
        file_view: BufferedFileView,
        file_path: std::path::PathBuf,
    },
    PlainText {
        component: PlainTextViewComponent,
        file_view: BufferedFileView,
        file_path: std::path::PathBuf,
    },
    FuzzyFinder(crate::fuzzy_finder::FuzzyFinderComponent),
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
        }
    }
}

pub struct AppContext<'a> {
    pub cols: usize,
    pub rows: usize,
    pub signals: &'a mut Vec<AppSignal>,
}

impl<'a> AppContext<'a> {
    pub fn emit(&mut self, signal: AppSignal) {
        self.signals.push(signal);
    }
}

pub trait Component {
    fn handle_action(
        &mut self,
        action: &AppAction,
        file_view: Option<&mut BufferedFileView>,
        ctx: &mut AppContext,
    ) -> crate::Result<bool>;
}

#[derive(Debug, Clone, Copy)]
pub struct HexViewComponent {
    pub cursor_offset: u64,
}

impl Default for HexViewComponent {
    fn default() -> Self {
        Self { cursor_offset: 0 }
    }
}

impl HexViewComponent {
    fn ensure_cursor_visible(
        &mut self,
        file_view: &mut BufferedFileView,
        cols: usize,
    ) -> crate::Result<()> {
        let view_start = file_view.buffer_offset() + file_view.start as u64;
        let view_end = file_view.buffer_offset() + file_view.data_end() as u64;

        if self.cursor_offset < view_start {
            let diff = view_start - self.cursor_offset;
            let lines = (diff + cols as u64 - 1) / cols as u64;
            file_view.slide_view(-(lines as i64 * cols as i64))?;
        } else if self.cursor_offset >= view_end {
            let diff = self.cursor_offset - view_end + 1;
            let lines = (diff + cols as u64 - 1) / cols as u64;
            file_view.slide_view(lines as i64 * cols as i64)?;
        }
        Ok(())
    }
}

impl Component for HexViewComponent {
    fn handle_action(
        &mut self,
        action: &AppAction,
        file_view: Option<&mut BufferedFileView>,
        ctx: &mut AppContext,
    ) -> crate::Result<bool> {
        let file_view = match file_view {
            Some(fv) => fv,
            None => return Ok(false),
        };
        let file_size_val = file_view.file_size().unwrap_or(0);

        match action {
            AppAction::Quit => {
                ctx.emit(AppSignal::Quit);
                Ok(true)
            }
            AppAction::MoveCursorLeft => {
                if self.cursor_offset > 0 {
                    self.cursor_offset -= 1;
                    self.ensure_cursor_visible(file_view, ctx.cols)?;
                    ctx.emit(AppSignal::MarkDirty);
                }
                Ok(true)
            }
            AppAction::MoveCursorRight => {
                if self.cursor_offset < file_size_val.saturating_sub(1) {
                    self.cursor_offset += 1;
                    self.ensure_cursor_visible(file_view, ctx.cols)?;
                    ctx.emit(AppSignal::MarkDirty);
                }
                Ok(true)
            }
            AppAction::MoveCursorUp => {
                if self.cursor_offset >= ctx.cols as u64 {
                    self.cursor_offset -= ctx.cols as u64;
                    self.ensure_cursor_visible(file_view, ctx.cols)?;
                    ctx.emit(AppSignal::MarkDirty);
                }
                Ok(true)
            }
            AppAction::MoveCursorDown => {
                if self.cursor_offset + (ctx.cols as u64) < file_size_val {
                    self.cursor_offset += ctx.cols as u64;
                    self.ensure_cursor_visible(file_view, ctx.cols)?;
                    ctx.emit(AppSignal::MarkDirty);
                }
                Ok(true)
            }
            AppAction::ScrollDownPage => {
                let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                file_view.slide_view(page_size_bytes)?;
                self.cursor_offset = self
                    .cursor_offset
                    .saturating_add(page_size_bytes as u64)
                    .min(file_size_val.saturating_sub(1));
                ctx.emit(AppSignal::MarkDirty);
                Ok(true)
            }
            AppAction::ScrollUpPage => {
                let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                file_view.slide_view(-page_size_bytes)?;
                self.cursor_offset = self.cursor_offset.saturating_sub(page_size_bytes as u64);
                ctx.emit(AppSignal::MarkDirty);
                Ok(true)
            }
            AppAction::ScrollToTop => {
                let current_offset = file_view.buffer_offset() + file_view.start as u64;
                file_view.slide_view(-(current_offset as i64))?;
                self.cursor_offset = 0;
                ctx.emit(AppSignal::MarkDirty);
                Ok(true)
            }
            AppAction::ScrollToBottom => {
                let page_size = (ctx.rows * ctx.cols) as u64;
                let target_view_start = file_size_val.saturating_sub(page_size);
                let current_offset = file_view.buffer_offset() + file_view.start as u64;
                file_view.slide_view(target_view_start as i64 - current_offset as i64)?;
                self.cursor_offset = file_size_val.saturating_sub(1);
                ctx.emit(AppSignal::MarkDirty);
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
    fn handle_action(
        &mut self,
        action: &AppAction,
        file_view: Option<&mut BufferedFileView>,
        ctx: &mut AppContext,
    ) -> crate::Result<bool> {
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
                if let Some(fv) = file_view {
                    let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                    fv.slide_view(-page_size_bytes)?;
                    ctx.emit(AppSignal::MarkDirty);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            AppAction::MoveCursorDown => {
                if let Some(fv) = file_view {
                    let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                    fv.slide_view(page_size_bytes)?;
                    ctx.emit(AppSignal::MarkDirty);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            _ => Ok(false),
        }
    }
}

pub struct UIApp {
    exit: bool,
    theme: Theme,
    pub bindings: KeyBindings,
    pub picker_config: PickerConfig,
    pub retained_capacity: usize,

    pub layers: Vec<AppLayer>,

    pub sequence_accumulator: Vec<(KeyCode, KeyModifiers)>,
    pub ambiguous_fallback: Option<AppAction>,
    pub last_key_time: Option<std::time::Instant>,

    // Caching/State Retention
    is_dirty: bool,                        // True if scroll or resize occurred
    last_area: Option<Rect>,               // Tracks screen area changes
    cached_layout: Option<LayoutSections>, // Remembers previous layout
    cached_hex_lines: Vec<String>,         // Retained formatted hex lines
    cached_str_lines: Vec<String>,         // Retained formatted ASCII lines
    cached_address_rows: Vec<String>,      // Retained formatted address rows
}

pub struct MainView<'a> {
    theme: &'a Theme,
    bindings: &'a KeyBindings,
    cached_address_rows: &'a [String],
    cached_hex_lines: &'a [String],
    cached_str_lines: &'a [String],
    layout: &'a LayoutSections,
    file_view: &'a BufferedFileView,
    file_path: &'a std::path::Path,
    cursor_offset: u64,
}

#[derive(Debug)]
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
        file_view: Option<BufferedFileView>,
        file_path: Option<std::path::PathBuf>,
        picker_config: PickerConfig,
        retained_capacity: usize,
    ) -> UIApp {
        let mut layers = Vec::new();
        if let (Some(fv), Some(fp)) = (file_view, file_path) {
            layers.push(AppLayer::Hex {
                component: HexViewComponent::default(),
                file_view: fv,
                file_path: fp,
            });
        } else {
            layers.push(AppLayer::Welcome(WelcomeComponent::new()));
        }

        Self {
            exit: false,
            theme: Theme::default(),
            bindings: KeyBindings::default(),
            picker_config,
            retained_capacity,
            layers,
            sequence_accumulator: Vec::new(),
            ambiguous_fallback: None,
            last_key_time: None,
            is_dirty: true,
            last_area: None,
            cached_layout: None,
            cached_hex_lines: Vec::new(),
            cached_str_lines: Vec::new(),
            cached_address_rows: Vec::new(),
        }
    }

    pub fn load_theme<P: AsRef<std::path::Path>>(&mut self, path: P) -> Result<&mut Self> {
        self.theme = Theme::from_file(path)?;
        Ok(self)
    }

    pub fn get_cursor_offset(&self) -> u64 {
        for layer in &self.layers {
            match layer {
                AppLayer::Hex { component, .. } => return component.cursor_offset,
                _ => {}
            }
        }
        0
    }

    pub fn replace_base_layer(&mut self, new_base: AppLayer) {
        if self.layers.is_empty() {
            self.layers.push(new_base);
        } else {
            self.layers[0] = new_base;
        }
        self.is_dirty = true;
    }

    pub fn open_file(&mut self, path: std::path::PathBuf) -> crate::Result<()> {
        let file = std::fs::OpenOptions::new().read(true).open(&path)?;
        let metadata = file.metadata()?;
        let final_capacity = std::cmp::min(metadata.len() as usize, self.retained_capacity);
        let buff_file = crate::buffered_file::BufferedFile::new(file, final_capacity);
        let cols = self
            .cached_layout
            .as_ref()
            .map(|l| l.bytes_per_line)
            .unwrap_or(16);
        let buff_view = BufferedFileView::new(buff_file, cols)?;
        
        let hex_layer = AppLayer::Hex {
            component: HexViewComponent::default(),
            file_view: buff_view,
            file_path: path,
        };

        self.replace_base_layer(hex_layer);

        self.cached_hex_lines.clear();
        self.cached_str_lines.clear();
        self.cached_address_rows.clear();
        self.is_dirty = true;
        Ok(())
    }

    pub fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        let mut last_tick = std::time::Instant::now();
        let tick_rate = std::time::Duration::from_millis(30);

        while !self.exit {
            terminal.draw(|frame| self.render_view(frame))?;

            // Periodic key timeout check
            self.check_key_timeout().map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
            })?;

            // Process events if any
            let _ = self.handle_events()?;

            // If 30ms has elapsed, run tick animation for welcome screen
            if last_tick.elapsed() >= tick_rate {
                for layer in &mut self.layers {
                    if let AppLayer::Welcome(welcome) = layer {
                        welcome.tick_animation();
                    }
                }
                last_tick = std::time::Instant::now();
            }

            // Small sleep to avoid eating 100% CPU when idle
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(())
    }

    fn render_view(&mut self, frame: &mut Frame) {
        let current_area = frame.area();

        // 1. Detect layout resizing
        if Some(current_area) != self.last_area {
            self.is_dirty = true;
            self.last_area = Some(current_area);
            self.cached_layout = Some(MainView::calculate_layouts(current_area));
        }

        // 2. Refresh viewport size inside the active Hex/PlainText layers only if dirty
        if self.is_dirty {
            if let Some(ref layout) = self.cached_layout {
                let cols = layout.bytes_per_line;
                let rows = layout.visible_rows;

                for layer in &mut self.layers {
                    match layer {
                        AppLayer::Hex { file_view, .. } | AppLayer::PlainText { file_view, .. } => {
                            file_view.resize(cols, rows);

                            let (str_slices, hex_slices) = file_view.split_to_lines(cols);
                            self.cached_hex_lines = hex_slices.iter().map(|s| s.to_string()).collect();
                            self.cached_str_lines = str_slices.iter().map(|s| s.to_string()).collect();

                            self.cached_address_rows = (0..rows)
                                .map(|r| {
                                    let start = file_view.row_start_offset(r, cols);
                                    let end = start + (cols as u64).saturating_sub(1);
                                    format!("{:016x}-{:016x}", start, end)
                                })
                                .collect();
                        }
                        _ => {}
                    }
                }
            }
            self.is_dirty = false;
        }

        // 3. Painter's Algorithm: Draw from bottom to top layer
        for layer in &mut self.layers {
            match layer {
                AppLayer::Welcome(welcome) => {
                    welcome.render(frame, &self.theme, &self.bindings);
                }
                AppLayer::Hex { file_view, file_path, component } => {
                    if let Some(ref layout) = self.cached_layout {
                        let view_widget = MainView {
                            theme: &self.theme,
                            bindings: &self.bindings,
                            cached_address_rows: &self.cached_address_rows,
                            cached_hex_lines: &self.cached_hex_lines,
                            cached_str_lines: &self.cached_str_lines,
                            layout,
                            file_view,
                            file_path,
                            cursor_offset: component.cursor_offset,
                        };
                        frame.render_widget(&view_widget, current_area);
                    }
                }
                AppLayer::PlainText { file_view, file_path, .. } => {
                    if let Some(ref layout) = self.cached_layout {
                        let view_widget = MainView {
                            theme: &self.theme,
                            bindings: &self.bindings,
                            cached_address_rows: &self.cached_address_rows,
                            cached_hex_lines: &self.cached_hex_lines,
                            cached_str_lines: &self.cached_str_lines,
                            layout,
                            file_view,
                            file_path,
                            cursor_offset: 0,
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
        if action == AppAction::Quit {
            self.exit = true;
            return Ok(());
        }

        let cols = self
            .cached_layout
            .as_ref()
            .map(|l| l.bytes_per_line)
            .unwrap_or(16);
        let rows = self
            .cached_layout
            .as_ref()
            .map(|l| l.visible_rows)
            .unwrap_or(10);

        let mut signals = Vec::new();

        {
            let mut ctx = AppContext {
                cols,
                rows,
                signals: &mut signals,
            };

            let mut consumed = false;
            for idx in (0..self.layers.len()).rev() {
                let layer = &mut self.layers[idx];
                match layer {
                    AppLayer::Welcome(welcome) => {
                        consumed = welcome.handle_action(&action, None, &mut ctx)?;
                    }
                    AppLayer::Hex { component, file_view, .. } => {
                        consumed = component.handle_action(&action, Some(file_view), &mut ctx)?;
                    }
                    AppLayer::PlainText { component, file_view, .. } => {
                        consumed = component.handle_action(&action, Some(file_view), &mut ctx)?;
                    }
                    AppLayer::FuzzyFinder(component) => {
                        consumed = component.handle_action(&action, None, &mut ctx)?;
                    }
                }
                if consumed {
                    break;
                }
            }

            if !consumed {
                match action {
                    AppAction::ToggleFuzzyFinder => {
                        let has_picker = self.layers.iter().any(|l| matches!(l, AppLayer::FuzzyFinder(_)));
                        if has_picker {
                            signals.push(AppSignal::PopLayer);
                        } else {
                            let mut finder = crate::fuzzy_finder::FuzzyFinderComponent::new(
                                std::env::current_dir().unwrap_or_default(),
                                &self.picker_config,
                            );
                            finder.active = true;
                            if let Some(ref picker) = finder.file_picker {
                                let _ = picker.trigger_full_rescan_async(&fff_search::SharedFrecency::default());
                            }
                            finder.update_search();
                            finder.update_preview(cols);
                            signals.push(AppSignal::PushLayer(AppLayer::FuzzyFinder(finder)));
                        }
                    }
                    _ => {}
                }
            }
        }

        // Process all emitted signals sequentially in one clean block
        for signal in signals {
            match signal {
                AppSignal::Quit => {
                    self.exit = true;
                }
                AppSignal::MarkDirty => {
                    self.is_dirty = true;
                }
                AppSignal::PopLayer => {
                    self.layers.pop();
                    self.is_dirty = true;
                }
                AppSignal::PushLayer(layer) => {
                    self.layers.push(layer);
                    self.is_dirty = true;
                }
                AppSignal::ReplaceBase(new_base) => {
                    self.replace_base_layer(new_base);
                }
                AppSignal::ToggleViewMode => {
                    if !self.layers.is_empty() {
                        let bottom_layer = self.layers.remove(0);
                        let new_base = match bottom_layer {
                            AppLayer::Hex { file_view, file_path, .. } => {
                                AppLayer::PlainText {
                                    component: PlainTextViewComponent,
                                    file_view,
                                    file_path,
                                }
                            }
                            AppLayer::PlainText { file_view, file_path, .. } => {
                                AppLayer::Hex {
                                    component: HexViewComponent::default(),
                                    file_view,
                                    file_path,
                                }
                            }
                            other => other,
                        };
                        self.replace_base_layer(new_base);
                    }
                }
                AppSignal::LoadFile(path) => {
                    self.open_file(path)?;
                }
            }
        }

        Ok(())
    }

    pub fn check_key_timeout(&mut self) -> crate::Result<()> {
        if let Some(last_time) = self.last_key_time {
            if last_time.elapsed() >= std::time::Duration::from_millis(500) {
                if let Some(action) = self.ambiguous_fallback.take() {
                    self.dispatch_action(action)?;
                }
                self.sequence_accumulator.clear();
                self.last_key_time = None;
            }
        }
        Ok(())
    }

    fn handle_events(&mut self) -> Result<Option<Event>> {
        if !crossterm::event::poll(std::time::Duration::from_millis(5))? {
            return Ok(None);
        }
        let event = event::read()?;
        match event {
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                let code = key_event.code;
                let mods = key_event.modifiers;

                let input_mode = self.layers.last().map(|l| l.input_mode()).unwrap_or(InputMode::Normal);

                // 1. Intercept Keyboard Events: Push key info into sequence_accumulator
                self.sequence_accumulator.push((code, mods));
                self.last_key_time = Some(std::time::Instant::now());

                // 2. Query Sequence Resolver
                let res = self.bindings.resolve_sequence(input_mode, &self.sequence_accumulator);

                // 3. Evaluate SequenceResult
                match res {
                    SequenceResult::Complete(action) => {
                        self.dispatch_action(action).map_err(|e| {
                            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                        })?;
                        self.sequence_accumulator.clear();
                        self.ambiguous_fallback = None;
                        self.last_key_time = None;
                    }
                    SequenceResult::Ambiguous(action) => {
                        self.ambiguous_fallback = Some(action);
                    }
                    SequenceResult::Pending => {
                        // Keep accumulating, wait for next key or timeout
                    }
                    SequenceResult::NoMatch => {
                        // Symmetrical Accumulator Fallback Re-evaluation Rule:
                        // If there is an ambiguous fallback action, dispatch it.
                        if let Some(fallback_action) = self.ambiguous_fallback.take() {
                            self.dispatch_action(fallback_action).map_err(|e| {
                                std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                            })?;
                        }

                        // Clear accumulator, but keep the final triggering key event!
                        self.sequence_accumulator.clear();
                        self.ambiguous_fallback = None;
                        self.last_key_time = None;

                        // Re-evaluate the final triggering key as a single-key sequence
                        self.sequence_accumulator.push((code, mods));
                        let re_res = self.bindings.resolve_sequence(input_mode, &self.sequence_accumulator);
                        match re_res {
                            SequenceResult::Complete(action) => {
                                self.dispatch_action(action).map_err(|e| {
                                    std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                                })?;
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
                                // Genuinely unmatched key, clear accumulator
                                self.sequence_accumulator.clear();
                            }
                        }
                    }
                }
                Ok(None)
            }
            Event::Resize(cols, rows) => {
                self.is_dirty = true;
                Ok(Some(Event::Resize(cols, rows)))
            }
            event => Ok(Some(event)),
        }
    }
}

impl<'a> MainView<'a> {
    fn format_size(bytes: u64) -> String {
        const KB: u64 = 1024;
        const MB: u64 = KB * 1024;
        const GB: u64 = MB * 1024;
        if bytes >= GB {
            format!("{:.2} GB", bytes as f64 / GB as f64)
        } else if bytes >= MB {
            format!("{:.2} MB", bytes as f64 / MB as f64)
        } else if bytes >= KB {
            format!("{:.2} KB", bytes as f64 / KB as f64)
        } else {
            format!("{} B", bytes)
        }
    }

    fn calculate_layouts(area: Rect) -> LayoutSections {
        use layout_consts::*;

        // TODO: (Hristo) when this config is extracted this should be a load time check
        assert!(HEX_VIEW_SECTION_WIDTH_CHAR.is_multiple_of(2));

        let total_width = area.width;
        let _total_height = area.height;

        // TODO: (Hristo) Add functionality to only display ascii string view aka "basic view" and by long fillchar
        // for rest. This way more of string can display per line

        let all_data_size = total_width.saturating_sub(ADDRESS_WIDTH_CHAR);

        let data_col_size = all_data_size / 3;

        let potential_hex_data_col_size = (data_col_size * 2).saturating_sub(BORDER_CHARS_COUNT);

        let mut hex_section_count = potential_hex_data_col_size / HEX_VIEW_SECTION_WIDTH_CHAR;
        let mut hex_separator_count = hex_section_count.saturating_sub(1);
        let mut hex_section_rem = potential_hex_data_col_size % HEX_VIEW_SECTION_WIDTH_CHAR;

        // TODO: Is there a simpler way to calculate layout for hex vs str.
        while hex_section_rem < hex_separator_count * HEX_VIEW_SEPARATOR_WIDTH_CHAR {
            hex_section_count -= 1;
            hex_separator_count -= 1;
            hex_section_rem += HEX_VIEW_SECTION_WIDTH_CHAR + 1;
        }

        //TODO: (Hristo) How can this be expression be simplified algebraically
        // let potential_partial_char_hex_secions =
        // ((hex_section_count * HEX_VIEW_SEPARATOR_WIDTH_CHAR) % (MAX_BYTES_PER_UTF8_CHAR * CHARS_PER_HEX_BYTE))
        // / HEX_VIEW_SECTION_WIDTH_CHAR;
        //
        // hex_section_count -= potential_partial_char_hex_secions;
        // hex_separator_count = hex_section_count - 1;

        let hex_data_col_size = hex_section_count * HEX_VIEW_SECTION_WIDTH_CHAR;
        let str_data_col_size = hex_data_col_size / 2;
        let hex_data_and_decoration_col_size = hex_data_col_size
            + (hex_separator_count * HEX_VIEW_SEPARATOR_WIDTH_CHAR)
            + BORDER_CHARS_COUNT;

        println!(
            "Total W: {total_width}, Addr W: {ADDRESS_WIDTH_CHAR}, Initial Data W: {all_data_size}, Hex W: {}, Str W: {}, Leftover W: {}",
            hex_data_col_size,
            str_data_col_size,
            all_data_size - (hex_data_and_decoration_col_size + str_data_col_size)
        );

        let root_layout = Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints(vec![
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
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
            bytes_per_line: hex_data_col_size.saturating_div(CHARS_PER_HEX_BYTE) as usize,
            visible_rows: (data_layout[1].height)
                .saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD)
                as usize,
        }
    }
}

impl<'a> Widget for &MainView<'a> {
    fn render(self, _area: Rect, buf: &mut Buffer) {
        let cursor_offset = self.cursor_offset;
        let file_view = self.file_view;
        let file_path = self.file_path;
        // Title Bar
        let title = Line::from(format!("{}", file_path.display()).bold());
        title
            .centered()
            .style(self.theme.title)
            .render(self.layout.header, buf);

        // Responsive Status/Footer Line
        let footer_width = self.layout.footer.width as usize;
        let file_size_val = file_view.file_size().unwrap_or(0);

        let view_start = file_view.buffer_offset() + file_view.start as u64;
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
        let left_sub = format!(" {} │ ", quit_key);

        let right_str = if footer_width >= 95 {
            format!(
                "View: 0x{:08x}-0x{:08x} │ Buf: {}/{} @ 0x{:08x} │ {} ({}%)  ",
                view_start,
                view_end,
                MainView::format_size(buf_loaded),
                MainView::format_size(buf_capacity),
                buf_start,
                MainView::format_size(file_size_val),
                percentage
            )
        } else if footer_width >= 65 {
            format!(
                "0x{:08x}-0x{:08x} │ {} ({}%)  ",
                view_start,
                view_end,
                MainView::format_size(file_size_val),
                percentage
            )
        } else {
            format!("{}%  ", percentage)
        };

        let left_len = left_block.len() + left_sub.len();
        let right_len = right_str.len();
        let padding_len = footer_width.saturating_sub(left_len + right_len);
        let padding_str = " ".repeat(padding_len);

        let status_line = Line::from(vec![
            Span::styled(left_block, self.theme.title.bold().reversed()),
            Span::styled(left_sub, self.theme.title),
            Span::styled(padding_str, self.theme.title),
            Span::styled(right_str, self.theme.title),
        ]);
        status_line.render(self.layout.footer, buf);

        // Core Block Structs
        let address_block = Block::default()
            .title("Address")
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_type(BorderType::Thick);

        let hex_block = Block::bordered()
            .title("Hex view")
            .border_set(border::THICK);

        let str_block = Block::default()
            .title("String view")
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_type(BorderType::Thick);

        // Extract Safe Inner Viewports (Decoupled coordinates!)
        let addr_inner = address_block.inner(self.layout.address);
        let hex_inner = hex_block.inner(self.layout.hex_view);
        let str_inner = str_block.inner(self.layout.str_view);

        // Render Panel Boundaries (Borders & Titles)
        address_block.render(self.layout.address, buf);
        hex_block.render(self.layout.hex_view, buf);
        str_block.render(self.layout.str_view, buf);

        let rows_count = self.layout.visible_rows;

        let max_draw_rows = rows_count
            .min(addr_inner.height as usize)
            .min(hex_inner.height as usize)
            .min(str_inner.height as usize);

        let separator_str = layout_consts::HEX_SECTION_SEPARATOR;
        let separator_width = separator_str.chars().count();
        let bytes_per_section = layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize;

        for r in 0..max_draw_rows {
            if r >= self.cached_address_rows.len()
                || r >= self.cached_hex_lines.len()
                || r >= self.cached_str_lines.len()
            {
                break;
            }
            let y = addr_inner.y + r as u16;
            let cols = self.layout.bytes_per_line;
            let row_start_offset = self.file_view.row_start_offset(r, cols);

            // 1. Draw Address (Dynamic, no magic offsets!)
            let addr_str = &self.cached_address_rows[r];
            let text = &addr_str[..addr_str.len().min(addr_inner.width as usize)];
            buf.set_string(addr_inner.x, y, text, self.theme.address);

            // 2. Draw Hex view line (Paints section-by-section and styles byte-by-byte!)
            let hex_line = &self.cached_hex_lines[r];
            let section_len_chars = bytes_per_section * 2;
            let mut hex_x = hex_inner.x;
            let mut char_count = 0;
            let mut char_idx_start = 0;
            let mut byte_col_idx = 0;

            for (byte_index, _) in hex_line.char_indices() {
                if char_count > 0 && char_count % section_len_chars == 0 {
                    let section_str = &hex_line[char_idx_start..byte_index];

                    // Style the hex section's bytes individually!
                    let mut local_x = hex_x;
                    for byte_col in (0..section_str.len()).step_by(2) {
                        if byte_col + 2 <= section_str.len() {
                            let byte_digits = &section_str[byte_col..byte_col + 2];
                            if let Ok(byte_val) = u8::from_str_radix(byte_digits, 16) {
                                let category = classify_byte(byte_val);
                                let mut style = self.theme.get_style(category);

                                let byte_file_offset = row_start_offset + byte_col_idx as u64;
                                if byte_file_offset == cursor_offset {
                                    style = style.reversed().bold();
                                }

                                if (local_x - hex_inner.x + 2) <= hex_inner.width {
                                    buf.set_string(local_x, y, byte_digits, style);
                                    local_x += 2;
                                }
                                byte_col_idx += 1;
                            }
                        }
                    }
                    hex_x += section_str.len() as u16;

                    // Render Section Separator if space permits
                    if (hex_x - hex_inner.x + separator_width as u16) <= hex_inner.width {
                        buf.set_string(hex_x, y, separator_str, self.theme.separator);
                        hex_x += separator_width as u16;
                    }
                    char_idx_start = byte_index;
                }
                char_count += 1;
            }
            // Paint trailing section bytes
            if char_idx_start < hex_line.len() {
                let section_str = &hex_line[char_idx_start..];
                let mut local_x = hex_x;
                for byte_col in (0..section_str.len()).step_by(2) {
                    if byte_col + 2 <= section_str.len() {
                        let byte_digits = &section_str[byte_col..byte_col + 2];
                        if let Ok(byte_val) = u8::from_str_radix(byte_digits, 16) {
                            let category = classify_byte(byte_val);
                            let mut style = self.theme.get_style(category);

                            let byte_file_offset = row_start_offset + byte_col_idx as u64;
                            if byte_file_offset == cursor_offset {
                                style = style.reversed().bold();
                            }

                            if (local_x - hex_inner.x + 2) <= hex_inner.width {
                                buf.set_string(local_x, y, byte_digits, style);
                                local_x += 2;
                            }
                            byte_col_idx += 1;
                        }
                    }
                }
            }

            // 3. Draw String view line (Styled character-by-character for perfect emoji/whitespace styling!)
            let str_line = &self.cached_str_lines[r];
            let mut str_x = str_inner.x;
            let mut char_idx_in_line = 0;

            for ch in str_line.chars() {
                if (str_x - str_inner.x) >= str_inner.width {
                    break;
                }

                let global_char_idx = (r * cols) + char_idx_in_line;

                let is_continuation = self
                    .file_view
                    .str_continuation_mask
                    .get(global_char_idx)
                    .copied()
                    .unwrap_or(false);

                let is_parent_of_multi_byte = !is_continuation && ch.len_utf8() > 1;

                // Encode UTF-8 character safely to buffer (zero heap allocation)
                let mut b = [0; 4];
                let ch_str: &str = ch.encode_utf8(&mut b);

                // Classify character to apply matching style using central special_chars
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
                    // Multi-byte character like an emoji
                    self.theme.style_printable
                };

                if is_continuation || is_parent_of_multi_byte {
                    style = style.underlined();
                }

                let char_file_offset = row_start_offset + char_idx_in_line as u64;
                if char_file_offset == cursor_offset {
                    style = style.reversed().bold();
                }

                buf.set_string(str_x, y, ch_str, style);
                str_x += 1;
                char_idx_in_line += 1;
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
    fn test_ui_app_init() {
        let picker_config = PickerConfig::default();
        let app = UIApp::new(None, None, picker_config, 1024);

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));
        assert_eq!(app.retained_capacity, 1024);
        assert_eq!(app.get_cursor_offset(), 0);
    }

    #[test]
    fn test_ui_app_open_file() {
        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(None, None, picker_config, 1024);

        let path = std::env::temp_dir().join("test_ui_app_open_file.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Hello Hexing Unit!").unwrap();
        }

        app.open_file(path.clone()).unwrap();

        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));
        assert_eq!(app.get_cursor_offset(), 0);
        assert_eq!(app.is_dirty, true);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_accumulator_no_match_fallback_reevaluation() {
        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(None, None, picker_config, 1024);
        
        let path = std::env::temp_dir().join("test_ui_reevaluation.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Some text for moving around! This has a lot more bytes to test navigation down.").unwrap();
        }
        app.open_file(path.clone()).unwrap();
        
        if let AppLayer::Hex { component, .. } = &mut app.layers[0] {
            component.cursor_offset = 16; // Start mid-row
        }

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.bindings.mappings.insert(
            (InputMode::Normal, vec![j_key, j_key]),
            AppAction::ToggleViewMode,
        );

        app.sequence_accumulator.push((KeyCode::Char('j'), KeyModifiers::NONE));
        app.last_key_time = Some(std::time::Instant::now());
        
        let input_mode = app.layers.last().map(|l| l.input_mode()).unwrap_or(InputMode::Normal);
        let res = app.bindings.resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(res, crate::config::SequenceResult::Ambiguous(AppAction::MoveCursorDown));
        app.ambiguous_fallback = Some(AppAction::MoveCursorDown);

        app.sequence_accumulator.push((KeyCode::Char('k'), KeyModifiers::NONE));
        let res_jk = app.bindings.resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(res_jk, crate::config::SequenceResult::NoMatch);

        if let Some(fb) = app.ambiguous_fallback.take() {
            app.dispatch_action(fb).unwrap();
        }
        assert_eq!(app.get_cursor_offset(), 16 + 16); // Moved Down

        app.sequence_accumulator.clear();

        app.sequence_accumulator.push((KeyCode::Char('k'), KeyModifiers::NONE));
        let re_res = app.bindings.resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(re_res, crate::config::SequenceResult::Complete(AppAction::MoveCursorUp));
        
        if let crate::config::SequenceResult::Complete(action) = re_res {
            app.dispatch_action(action).unwrap();
            app.sequence_accumulator.clear();
        }
        assert_eq!(app.get_cursor_offset(), 16); // Moved back Up!

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_key_timeout_fallback_execution() {
        let picker_config = PickerConfig::default();
        let mut app = UIApp::new(None, None, picker_config, 1024);
        
        let path = std::env::temp_dir().join("test_ui_timeout.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Some text for moving around! This has a lot more bytes to test navigation down.").unwrap();
        }
        app.open_file(path.clone()).unwrap();
        
        if let AppLayer::Hex { component, .. } = &mut app.layers[0] {
            component.cursor_offset = 16;
        }

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.bindings.mappings.insert(
            (InputMode::Normal, vec![j_key, j_key]),
            AppAction::ToggleViewMode,
        );

        app.sequence_accumulator.push((KeyCode::Char('j'), KeyModifiers::NONE));
        app.ambiguous_fallback = Some(AppAction::MoveCursorDown);
        
        app.last_key_time = Some(std::time::Instant::now() - std::time::Duration::from_millis(600));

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
        let mut app = UIApp::new(None, None, picker_config, 1024);

        // Initially we are on the Welcome screen (base layer index 0)
        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        // Let's manually trigger a ToggleViewMode action to verify base swapping
        app.dispatch_action(AppAction::ToggleViewMode).unwrap();

        // Welcome screen does not toggle, so base layer should still be Welcome
        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        // Create a dummy hex base layer to test direct replacement
        let path = std::env::temp_dir().join("test_replace_base.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Replace base testing").unwrap();
        }

        let file = std::fs::OpenOptions::new().read(true).open(&path).unwrap();
        let buff_file = crate::buffered_file::BufferedFile::new(file, 100);
        let buff_view = BufferedFileView::new(buff_file, 16).unwrap();

        let hex_layer = AppLayer::Hex {
            component: HexViewComponent::default(),
            file_view: buff_view,
            file_path: path.clone(),
        };

        // Replace base using our helper
        app.replace_base_layer(hex_layer);
        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));

        // Now dispatch a ToggleViewMode which will trigger a base transition to PlainText
        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        assert!(matches!(app.layers[0], AppLayer::PlainText { .. }));

        // Toggle back to Hex
        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        assert!(matches!(app.layers[0], AppLayer::Hex { .. }));

        let _ = std::fs::remove_file(&path);
    }
}
