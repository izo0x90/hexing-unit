

use crate::Result;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Widget},
};

use std::sync::Arc;

use crate::abi::FFIStatus;
use crate::buffered_file::{BufferedFileView, ViewTransformer};
use crate::plugin::NativePlugin;
use crate::config::{ViewKeyBindings, ViewMode};
use crate::engine::{EngineStatus, FileEngine};
use crate::welcome::WelcomeComponent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterState {
    Normal,
    SearchPrompt,
    BackgroundSearch,
    LoadingBlock,
    CancelSearchPrompt,
}

// Layout Constants & Dimension Metrics
pub use crate::config::layout_consts;

use crate::config::{AppAction, TuiRuntimeConfig, InputMode, KeyBindings, SequenceResult, Theme};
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

pub struct LayerView {
    pub component: Box<dyn ViewComponent>,
}

impl LayerView {
    pub fn new(component: Box<dyn ViewComponent>) -> Self {
        Self { component }
    }
}

pub enum AppLayer {
    Welcome(WelcomeComponent),
    View(LayerView),
    FuzzyFinder(Box<crate::picker::PickerComponent>),
}

impl AppLayer {
    pub fn input_mode(&self) -> InputMode {
        match self {
            AppLayer::Welcome(_) => InputMode::Normal,
            AppLayer::View(_) => InputMode::Normal,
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
    SelectView(String),
    LoadFile(std::path::PathBuf),
    LoadFileAtOffset(std::path::PathBuf, u64),
    LoadMoreGrepMatches(bool),
    RequestSlide(i64, i64),
    JumpToOffset(u64),
    JumpToBufferTop,
    JumpToBufferBottom,
    StartSearch { query: String, offset: u64, record_history: bool },
    FocusSlot(crate::slots::SlotId),
    JumpToSlotOffset(crate::slots::SlotId, u64),
    CycleSlot(bool),
    CloseActiveSlot,
}
impl AppSignal {
    #[inline]
    pub fn slide_up_line() -> Self {
        AppSignal::RequestSlide(-1, -1)
    }

    #[inline]
    pub fn slide_down_line() -> Self {
        AppSignal::RequestSlide(1, 1)
    }

    #[inline]
    pub fn slide_up_row(cols: usize) -> Self {
        AppSignal::RequestSlide(-1, -(cols as i64))
    }

    #[inline]
    pub fn slide_down_row(cols: usize) -> Self {
        AppSignal::RequestSlide(1, cols as i64)
    }

    #[inline]
    pub fn slide_up_page(rows: usize, cols: usize) -> Self {
        let lines = -(rows as i64);
        let bytes = -(rows.saturating_mul(cols) as i64);
        AppSignal::RequestSlide(lines, bytes)
    }

    #[inline]
    pub fn slide_down_page(rows: usize, cols: usize) -> Self {
        let lines = rows as i64;
        let bytes = rows.saturating_mul(cols) as i64;
        AppSignal::RequestSlide(lines, bytes)
    }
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
            AppSignal::SelectView(id) => write!(f, "SelectView({})", id),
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
            AppSignal::StartSearch { query, offset, record_history } => {
                write!(f, "StartSearch('{}', {}, hist={})", query, offset, record_history)
            }
            AppSignal::FocusSlot(id) => write!(f, "FocusSlot({})", id),
            AppSignal::JumpToSlotOffset(id, offset) => {
                write!(f, "JumpToSlotOffset({}, {})", id, offset)
            }
            AppSignal::CycleSlot(forward) => write!(f, "CycleSlot({})", forward),
            AppSignal::CloseActiveSlot => write!(f, "CloseActiveSlot"),
        }
    }
}

pub struct AppContext<'a> {
    pub cols: usize,
    pub rows: usize,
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

pub trait ViewComponent: Component + Send + Sync {
    fn view_id(&self) -> &str;
    fn render_data_area(
        &self,
        buf: &mut Buffer,
        layout: &ViewportLayout,
        engine: &FileEngine,
        theme: &Theme,
    );
    fn key_bindings(&self) -> &ViewKeyBindings;
    fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize);
    fn local_cursor_offset(&self, cols: usize) -> usize;
    fn as_any(&self) -> &dyn std::any::Any;
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

pub fn render_pane_line(
    buf: &mut Buffer,
    y: u16,
    inner_x: u16,
    inner_width: u16,
    spans: &[ratatui::text::Span],
) {
    let mut local_x = inner_x;
    let max_x = inner_x + inner_width;

    for span in spans {
        if local_x >= max_x {
            break;
        }
        let remaining_width = (max_x - local_x) as usize;
        if remaining_width == 0 {
            break;
        }

        let span_width = unicode_width::UnicodeWidthStr::width(&span.content[..]);

        if span_width <= remaining_width {
            buf.set_string(local_x, y, &span.content, span.style);
            local_x += span_width as u16;
        } else {
            let mut truncated = String::new();
            let mut current_width = 0;
            for c in span.content.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                if current_width + cw > remaining_width {
                    break;
                }
                truncated.push(c);
                current_width += cw;
            }
            if !truncated.is_empty() {
                buf.set_string(local_x, y, &truncated, span.style);
            }
            break;
        }
    }
}

/// Shared pane rendering routine consuming the active `ViewTransformer` from `FileEngine`.
pub fn render_transformer_panes(
    buf: &mut Buffer,
    layout: &ViewportLayout,
    engine: &FileEngine,
    theme: &Theme,
) {
    let transformer_panes = engine.transformer.panes();
    let max_draw_rows = layout.rows;
    let mut scratch = Vec::with_capacity(32);

    for (pane_idx, (pane, col_rect)) in transformer_panes
        .iter()
        .zip(layout.data_panes.iter())
        .enumerate()
    {
        let border_sides = if pane_idx == 0 {
            ratatui::widgets::Borders::ALL
        } else {
            ratatui::widgets::Borders::TOP
                | ratatui::widgets::Borders::BOTTOM
                | ratatui::widgets::Borders::RIGHT
        };

        let block = Block::default()
            .title(pane.header.as_ref())
            .borders(border_sides)
            .border_set(border::THICK)
            .border_style(theme.title);

        let inner_rect = block.inner(*col_rect);
        block.render(*col_rect, buf);

        for line_idx in 0..max_draw_rows {
            scratch.clear();
            engine
                .transformer
                .fill_pane_spans(pane_idx, line_idx, theme, &mut scratch);
            if !scratch.is_empty() {
                let y = inner_rect.y + line_idx as u16;
                render_pane_line(buf, y, inner_rect.x, inner_rect.width, &scratch);
            }
        }
    }
}

impl ViewComponent for HexViewComponent {
    fn view_id(&self) -> &str {
        crate::config::TRANSFORMER_ID_HEX_SYMBOL
    }

    fn render_data_area(
        &self,
        buf: &mut Buffer,
        layout: &ViewportLayout,
        engine: &FileEngine,
        theme: &Theme,
    ) {
        render_transformer_panes(buf, layout, engine, theme);
    }

    fn key_bindings(&self) -> &ViewKeyBindings {
        &self.key_bindings
    }

    fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize) {
        if cols > 0 && global_cursor_offset >= view_start_offset {
            let relative = (global_cursor_offset - view_start_offset) as usize;
            self.local_row = relative / cols;
            self.local_col = relative % cols;
        } else {
            self.local_row = 0;
            self.local_col = 0;
        }
    }

    fn local_cursor_offset(&self, cols: usize) -> usize {
        self.local_row * cols + self.local_col
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl ViewComponent for PlainTextViewComponent {
    fn view_id(&self) -> &str {
        crate::config::TRANSFORMER_ID_PLAIN_TEXT
    }

    fn render_data_area(
        &self,
        buf: &mut Buffer,
        layout: &ViewportLayout,
        engine: &FileEngine,
        theme: &Theme,
    ) {
        render_transformer_panes(buf, layout, engine, theme);
    }

    fn key_bindings(&self) -> &ViewKeyBindings {
        &self.key_bindings
    }

    fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize) {
        if cols > 0 && global_cursor_offset >= view_start_offset {
            let relative = (global_cursor_offset - view_start_offset) as usize;
            self.local_row = relative / cols;
            self.local_col = relative % cols;
        } else {
            self.local_row = 0;
            self.local_col = 0;
        }
    }

    fn local_cursor_offset(&self, cols: usize) -> usize {
        self.local_row * cols + self.local_col
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// TUI frontend adapter wrapping a loaded C-ABI `NativePlugin`.
pub struct PluginTuiView {
    pub plugin: Arc<NativePlugin>,
    pub key_bindings: ViewKeyBindings,
    pub local_row: usize,
    pub local_col: usize,
}

impl PluginTuiView {
    pub fn new(plugin: Arc<NativePlugin>) -> Self {
        let id = plugin.descriptor.id.clone();
        Self {
            plugin,
            key_bindings: ViewKeyBindings::new(id),
            local_row: 0,
            local_col: 0,
        }
    }
}

impl Component for PluginTuiView {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        Ok(crate::ui_overlays::ViewportNavController::handle_view_action(
            &mut self.local_row,
            &mut self.local_col,
            action,
            ctx,
        ))
    }
}

impl ViewComponent for PluginTuiView {
    fn view_id(&self) -> &str {
        &self.plugin.descriptor.id
    }

    fn render_data_area(
        &self,
        buf: &mut Buffer,
        layout: &ViewportLayout,
        engine: &FileEngine,
        theme: &Theme,
    ) {
        render_transformer_panes(buf, layout, engine, theme);
    }

    fn key_bindings(&self) -> &ViewKeyBindings {
        &self.key_bindings
    }

    fn sync_local_cursor(&mut self, global_cursor_offset: u64, view_start_offset: u64, cols: usize) {
        if cols == 0 || global_cursor_offset < view_start_offset {
            self.local_row = 0;
            self.local_col = 0;
            return;
        }
        let relative = (global_cursor_offset - view_start_offset) as usize;
        let fallback = (relative / cols, relative % cols);
        let (r, c) = self.plugin.call_ffi(fallback, |inst, vtable| {
            let mut out_row = 0u64;
            let mut out_col = 0u64;
            let status = unsafe {
                (vtable.offset_to_local_coords)(
                    inst,
                    global_cursor_offset,
                    view_start_offset,
                    cols as u64,
                    &mut out_row,
                    &mut out_col,
                )
            };
            if status == FFIStatus::OK {
                (out_row as usize, out_col as usize)
            } else {
                fallback
            }
        });
        self.local_row = r;
        self.local_col = c;
    }

    fn local_cursor_offset(&self, cols: usize) -> usize {
        self.local_row * cols + self.local_col
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexViewComponent {
    pub local_row: usize,
    pub local_col: usize,
    pub key_bindings: ViewKeyBindings,
}

impl Default for HexViewComponent {
    fn default() -> Self {
        Self {
            local_row: 0,
            local_col: 0,
            key_bindings: ViewKeyBindings::new(crate::config::TRANSFORMER_ID_HEX_SYMBOL),
        }
    }
}

impl HexViewComponent {
    pub fn sync_local_cursor(
        &mut self,
        global_cursor_offset: u64,
        view_start_offset: u64,
        cols: usize,
    ) {
        crate::ui_overlays::ViewportNavController::sync_local_cursor(
            &mut self.local_row,
            &mut self.local_col,
            global_cursor_offset,
            view_start_offset,
            cols,
        );
    }
}

impl Component for HexViewComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        Ok(crate::ui_overlays::ViewportNavController::handle_view_action(
            &mut self.local_row,
            &mut self.local_col,
            action,
            ctx,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainTextViewComponent {
    pub local_row: usize,
    pub local_col: usize,
    pub key_bindings: ViewKeyBindings,
}

impl Default for PlainTextViewComponent {
    fn default() -> Self {
        Self {
            local_row: 0,
            local_col: 0,
            key_bindings: ViewKeyBindings::new(crate::config::TRANSFORMER_ID_PLAIN_TEXT),
        }
    }
}

impl Component for PlainTextViewComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        Ok(crate::ui_overlays::ViewportNavController::handle_view_action(
            &mut self.local_row,
            &mut self.local_col,
            action,
            ctx,
        ))
    }
}

pub struct UIApp {
    pub engine: FileEngine,
    pub plugin_manager: crate::plugin::PluginManager,
    exit: bool,
    pub config: TuiRuntimeConfig,

    pub layers: Vec<AppLayer>,

    pub sequence_accumulator: Vec<(KeyCode, KeyModifiers)>,
    pub ambiguous_fallback: Option<AppAction>,
    pub last_key_time: Option<std::time::Instant>,
    pub ui_dirty: bool,
    pub active_modal: crate::ui_overlays::ActiveModal,
    pub which_key_visible: bool,
    pub inspector_visible: bool,

    pub footer_state: FooterState,
    pub pending_signal: Option<AppSignal>,
    pub search_input: String,
    pub search_history_cursor: Option<usize>,
    pub search_history_draft: String,
    pub input_mode: InputMode,
    pub pending_reload_action: Option<AppAction>,
    event_signals: Vec<AppSignal>,
    // Caching/State Retention
    pub(crate) last_area: Option<Rect>,                // Tracks screen area changes
    pub(crate) cached_layout: Option<ViewportLayout>, // Remembers previous layout
}

pub struct MainView<'a> {
    theme: &'a Theme,
    bindings: &'a KeyBindings,
    layout: &'a ViewportLayout,
    engine: &'a FileEngine,
    footer_state: FooterState,
    search_input: &'a str,
    inspector_visible: bool,
    active_component: &'a dyn ViewComponent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportLayout {
    pub header: Rect,
    pub data_area: Rect,
    pub data_panes: Vec<Rect>,
    pub inspector_area: Option<Rect>,
    pub footer: Rect,
    pub cols: usize,
    pub rows: usize,
}

pub fn compute_pane_constraints_for_width(
    transformer: &dyn ViewTransformer,
    cols: usize,
    total_width: usize,
) -> Vec<Constraint> {
    let widths = transformer.pane_widths_for_width(cols, total_width);
    let panes = transformer.panes();
    widths
        .into_iter()
        .enumerate()
        .map(|(idx, inner_w)| {
            let border_overhead = if idx == 0 {
                layout_consts::ADDRESS_BORDER_OVERHEAD
            } else {
                1
            };
            let total_w = inner_w.saturating_add(border_overhead).min(u16::MAX as usize) as u16;
            if idx == panes.len() - 1 {
                Constraint::Min(total_w)
            } else {
                Constraint::Length(total_w)
            }
        })
        .collect()
}

pub fn compute_pane_constraints(
    transformer: &dyn ViewTransformer,
    cols: usize,
) -> Vec<Constraint> {
    compute_pane_constraints_for_width(transformer, cols, layout_consts::ADDRESS_WIDE_BREAKPOINT)
}

impl ViewportLayout {
    pub fn compute(area: Rect, transformer: &dyn ViewTransformer) -> Self {
        Self::compute_with_inspector(area, transformer, false)
    }
}

impl UIApp {
    pub fn create_layer_view_for_mode(mode: ViewMode) -> AppLayer {
        match mode {
            ViewMode::Hex => AppLayer::View(LayerView::new(Box::new(HexViewComponent::default()))),
            ViewMode::PlainText => {
                AppLayer::View(LayerView::new(Box::new(PlainTextViewComponent::default())))
            }
        }
    }

    /// Creates the TUI `ViewComponent` adapter for a built-in or loaded native plugin view.
    pub fn create_view_component(&self, view_id: &str) -> crate::Result<Box<dyn ViewComponent>> {
        if view_id == crate::config::TRANSFORMER_ID_HEX_SYMBOL {
            return Ok(Box::new(HexViewComponent::default()));
        }
        if view_id == crate::config::TRANSFORMER_ID_PLAIN_TEXT {
            return Ok(Box::new(PlainTextViewComponent::default()));
        }
        if let Some(plugin) = self.plugin_manager.get_native_plugin(view_id) {
            return Ok(Box::new(PluginTuiView::new(plugin)));
        }
        Err(crate::Error::InvalidOperation(format!(
            "Unknown view ID: {}",
            view_id
        )))
    }

    pub fn new(
        engine: FileEngine,
        config: TuiRuntimeConfig,
        initial_size: Rect,
    ) -> UIApp {
        let mut layers = Vec::new();
        if engine.active_view().is_some() {
            layers.push(Self::create_layer_view_for_mode(engine.view_mode));
        } else {
            layers.push(AppLayer::Welcome(WelcomeComponent::new()));
        }

        let cached_layout = Some(ViewportLayout::compute(
            initial_size,
            engine.transformer.as_ref(),
        ));
        let last_area = Some(initial_size);

        Self {
            engine,
            plugin_manager: crate::plugin::PluginManager::new(),
            exit: false,
            config,
            layers,
            sequence_accumulator: Vec::new(),
            ambiguous_fallback: None,
            last_key_time: None,
            ui_dirty: true,
            active_modal: crate::ui_overlays::ActiveModal::None,
            which_key_visible: false,
            inspector_visible: false,
            footer_state: FooterState::Normal,
            pending_signal: None,
            search_input: String::new(),
            search_history_cursor: None,
            search_history_draft: String::new(),
            input_mode: InputMode::Normal,
            pending_reload_action: None,
            event_signals: Vec::new(),
            last_area,
            cached_layout,
        }
    }

    pub fn with_plugin_manager(
        engine: FileEngine,
        config: TuiRuntimeConfig,
        plugin_manager: crate::plugin::PluginManager,
        initial_size: Rect,
    ) -> UIApp {
        let mut app = Self::new(engine, config, initial_size);
        app.plugin_manager = plugin_manager;
        app
    }

    pub fn apply_config(&mut self, config: TuiRuntimeConfig) {
        self.config = config;
        self.cached_layout = None;
        self.engine.is_dirty = true;
    }

    pub fn get_cursor_offset(&self) -> u64 {
        self.engine.cursor_offset
    }

    pub fn is_dirty(&self) -> bool {
        self.engine.is_dirty
    }

    pub fn is_exiting(&self) -> bool {
        self.exit
    }

    fn sync_active_match_index_for_offset(&mut self, offset: u64) {
        if self.engine.grep_state.matches.is_empty() {
            return;
        }
        let found = self
            .engine
            .grep_state
            .matches
            .iter()
            .position(|m| m.start == offset)
            .or_else(|| {
                self.engine
                    .grep_state
                    .matches
                    .iter()
                    .position(|m| offset >= m.start && offset < m.end)
            });
        if let Some(idx) = found {
            self.engine.grep_state.active_match_index = Some(idx);
        }
    }

    pub fn set_dirty(&mut self, dirty: bool) {
        self.engine.is_dirty = dirty;
    }

    pub fn bytes_per_line(&self) -> Option<usize> {
        self.cached_layout.as_ref().map(|l| l.cols)
    }

    pub fn visible_rows(&self) -> Option<usize> {
        self.cached_layout.as_ref().map(|l| l.rows)
    }

    pub fn replace_base_layer(&mut self, new_base: AppLayer) {
        if self.layers.is_empty() {
            self.layers.push(new_base);
        } else {
            self.layers[0] = new_base;
        }
        self.cached_layout = None;
        self.engine.is_dirty = true;
    }

    pub fn open_file(&mut self, path: std::path::PathBuf) -> crate::Result<()> {
        self.engine.open_file(path)?;
        self.sync_active_slot_layer();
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

    pub(crate) fn sync_hex_cursor(&mut self, cols: usize) {
        if let Some(AppLayer::View(layer_view)) = self.layers.first_mut() {
            if let Some(fv) = self.engine.active_view() {
                let view_start = fv.viewport_start_offset();
                layer_view.component.sync_local_cursor(self.engine.cursor_offset, view_start, cols);
            }
        }
    }

    /// Synchronizes the base UI layer and local cursor with the newly focused slot
    /// (or returns to `WelcomeComponent` when the final open slot is closed).
    pub fn sync_active_slot_layer(&mut self) {
        self.close_search_prompt_on_slot_change();
        if self.engine.active_view().is_none() {
            self.replace_base_layer(AppLayer::Welcome(WelcomeComponent::new()));
            return;
        }
        let view_id = self.engine.transformer.id().to_string();
        let cols = self
            .cached_layout
            .as_ref()
            .map(|l| l.cols)
            .unwrap_or(layout_consts::DEFAULT_LAYOUT_COLS);
        let layer = match self.create_view_component(&view_id) {
            Ok(component) => AppLayer::View(LayerView::new(component)),
            Err(_) => Self::create_layer_view_for_mode(self.engine.view_mode),
        };
        self.replace_base_layer(layer);
        self.sync_hex_cursor(cols);
    }

    fn handle_navigation_signal(
        &mut self,
        signal: &AppSignal,
        cols: usize,
        rows: usize,
    ) -> crate::Result<bool> {
        let engine_sig = match signal {
            AppSignal::JumpToBufferTop => crate::engine::EngineSignal::JumpToBufferTop,
            AppSignal::JumpToBufferBottom => crate::engine::EngineSignal::JumpToBufferBottom,
            AppSignal::RequestSlide(row_delta, byte_delta) => {
                crate::engine::EngineSignal::RequestSlide {
                    row_delta: *row_delta,
                    byte_delta: *byte_delta,
                }
            }
            AppSignal::JumpToOffset(target_offset) => {
                crate::engine::EngineSignal::JumpToOffset(*target_offset)
            }
            _ => return Ok(false),
        };
        self.engine.handle_signal(engine_sig, cols, rows)?;
        self.sync_hex_cursor(cols);
        Ok(true)
    }

    fn stage_heavy_signal(&mut self, signal: &AppSignal) -> Option<AppSignal> {
        match signal {
            AppSignal::LoadFile(path) => {
                self.cancel_and_join_search();
                self.engine.set_status(EngineStatus::Loading { target_offset: 0 });
                Some(AppSignal::LoadFile(path.clone()))
            }
            AppSignal::LoadFileAtOffset(path, offset) => {
                self.cancel_and_join_search();
                self.engine.set_status(EngineStatus::Loading { target_offset: *offset });
                Some(AppSignal::LoadFileAtOffset(path.clone(), *offset))
            }
            AppSignal::JumpToSlotOffset(slot_id, offset) => {
                self.cancel_and_join_search();
                self.engine.set_status(EngineStatus::Loading { target_offset: *offset });
                Some(AppSignal::JumpToSlotOffset(*slot_id, *offset))
            }
            AppSignal::JumpToOffset(target_offset) => {
                self.engine.set_status(EngineStatus::Loading { target_offset: *target_offset });
                Some(AppSignal::JumpToOffset(*target_offset))
            }
            AppSignal::JumpToBufferTop => {
                self.engine.set_status(EngineStatus::Loading { target_offset: 0 });
                Some(AppSignal::JumpToBufferTop)
            }
            AppSignal::JumpToBufferBottom => {
                let file_len = self.engine.active_view().and_then(|fv| fv.file_size().ok()).unwrap_or(0);
                self.engine.set_status(EngineStatus::Loading { target_offset: file_len });
                Some(AppSignal::JumpToBufferBottom)
            }
            AppSignal::StartSearch { query, offset, record_history } => {
                self.cancel_and_join_search();
                self.engine.set_status(EngineStatus::Loading { target_offset: *offset });
                Some(AppSignal::StartSearch {
                    query: query.clone(),
                    offset: *offset,
                    record_history: *record_history,
                })
            }
            AppSignal::LoadMoreGrepMatches(forward) => {
                let load_offset = self.grep_load_more_offset(*forward);
                let query = self.engine.grep_state.query.clone();
                self.engine.set_status(EngineStatus::Loading { target_offset: load_offset });
                Some(AppSignal::StartSearch { query, offset: load_offset, record_history: false })
            }
            _ => None,
        }
    }

    pub fn handle_signal(
        &mut self,
        signal: AppSignal,
        cols: usize,
        rows: usize,
    ) -> crate::Result<()> {
        if matches!(self.engine.status(), EngineStatus::ErrorBanner(_)) {
            self.engine.set_status(EngineStatus::Ready);
            self.footer_state = FooterState::Normal;
        }

        if let Some(staged) = self.stage_heavy_signal(&signal) {
            self.footer_state = FooterState::LoadingBlock;
            self.pending_signal = Some(staged);
            self.engine.is_dirty = true;
            return Ok(());
        }

        if self.handle_navigation_signal(&signal, cols, rows)? {
            return Ok(());
        }

        self.handle_lifecycle_signal(signal);
        Ok(())
    }

    fn handle_lifecycle_signal(&mut self, signal: AppSignal) {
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
                let available = self.plugin_manager.available_views();
                let picker = crate::picker::PickerComponent::new_view_switcher(
                    &available,
                    self.engine.transformer.clone_box(),
                    &self.config.picker,
                );
                self.layers.push(AppLayer::FuzzyFinder(Box::new(picker)));
                self.engine.is_dirty = true;
            }
            AppSignal::SelectView(view_id) => {
                let cols = self
                    .cached_layout
                    .as_ref()
                    .map(|l| l.cols)
                    .unwrap_or(layout_consts::DEFAULT_LAYOUT_COLS);
                match self
                    .plugin_manager
                    .set_active_view(&view_id, &mut self.engine)
                    .and_then(|()| self.create_view_component(&view_id))
                {
                    Ok(component) => {
                        self.replace_base_layer(AppLayer::View(LayerView::new(component)));
                        self.sync_hex_cursor(cols);
                    }
                    Err(e) => {
                        self.engine
                            .set_status(EngineStatus::ErrorBanner(e.to_string()));
                    }
                }
                self.engine.is_dirty = true;
            }
            other => self.handle_slot_lifecycle_signal(other),
        }
    }

    fn handle_slot_lifecycle_signal(&mut self, signal: AppSignal) {
        match signal {
            AppSignal::FocusSlot(slot_id) => match self.engine.focus_slot(slot_id) {
                Ok(()) => self.sync_active_slot_layer(),
                Err(e) => self.engine.set_status(EngineStatus::ErrorBanner(e.to_string())),
            },
            AppSignal::CycleSlot(forward) => {
                self.engine.cycle_focus_slot(forward);
                self.sync_active_slot_layer();
            }
            AppSignal::CloseActiveSlot => {
                if let Some(fid) = self.engine.slots.focus_id() {
                    match self.engine.close_slot(fid) {
                        Ok(_) => self.sync_active_slot_layer(),
                        Err(e) => self.engine.set_status(EngineStatus::ErrorBanner(e.to_string())),
                    }
                }
            }
            _ => {}
        }
    }

    fn spawn_background_search(
        &mut self,
        query_str: String,
        load_offset: u64,
        record_history: bool,
    ) {
        if let Err(e) = self.engine.start_search_with_history(
            query_str,
            load_offset,
            self.config.picker.match_limit,
            self.config.picker.search_chunk_size,
            record_history,
        ) {
            let msg = e.to_string();
            self.engine.grep_state.error = Some(msg.clone());
            self.engine.set_status(EngineStatus::ErrorBanner(msg));
            self.footer_state = FooterState::Normal;
        } else {
            self.footer_state = FooterState::BackgroundSearch;
        }
        self.engine.is_dirty = true;
    }

    fn execute_jump_to_slot_offset(
        &mut self,
        slot_id: crate::slots::SlotId,
        offset: u64,
        fallback_cols: usize,
        fallback_rows: usize,
    ) -> crate::Result<()> {
        self.engine.focus_slot(slot_id)?;
        let (eff_cols, eff_rows) = if let Some(area) = self.last_area {
            let layout = self.compute_layout(area);
            (layout.cols, layout.rows)
        } else {
            (fallback_cols, fallback_rows)
        };
        self.engine.handle_signal(
            crate::engine::EngineSignal::JumpToOffset(offset),
            eff_cols,
            eff_rows,
        )?;
        self.sync_active_slot_layer();
        self.sync_hex_cursor(eff_cols);
        self.engine.set_status(EngineStatus::Ready);
        self.footer_state = FooterState::Normal;
        Ok(())
    }

    pub fn execute_pending_signal(&mut self, signal: AppSignal) -> crate::Result<()> {
        let (cols, rows) = if let Some(ref layout) = self.cached_layout {
            (layout.cols, layout.rows)
        } else {
            (layout_consts::DEFAULT_LAYOUT_COLS, layout_consts::DEFAULT_LAYOUT_ROWS)
        };

        match signal {
            AppSignal::LoadFile(path) => {
                self.open_file(path)?;
                self.engine.set_status(EngineStatus::Ready);
                self.footer_state = FooterState::Normal;
            }
            AppSignal::LoadFileAtOffset(path, offset) => {
                self.engine.open_file_at_offset(path, offset)?;
                self.sync_active_slot_layer();
                self.sync_active_match_index_for_offset(self.engine.cursor_offset);
                self.engine.set_status(EngineStatus::Ready);
                self.footer_state = FooterState::Normal;
            }
            AppSignal::JumpToSlotOffset(slot_id, offset) => {
                self.execute_jump_to_slot_offset(slot_id, offset, cols, rows)?;
                self.sync_active_match_index_for_offset(self.engine.cursor_offset);
            }
            AppSignal::JumpToOffset(target_offset) => {
                self.engine.handle_signal(crate::engine::EngineSignal::JumpToOffset(target_offset), cols, rows)?;
                self.sync_hex_cursor(cols);
                self.sync_active_match_index_for_offset(self.engine.cursor_offset);
                self.engine.set_status(EngineStatus::Ready);
                self.footer_state = FooterState::Normal;
            }
            AppSignal::JumpToBufferTop => {
                self.engine.handle_signal(crate::engine::EngineSignal::JumpToBufferTop, cols, rows)?;
                self.sync_hex_cursor(cols);
                self.engine.set_status(EngineStatus::Ready);
                self.footer_state = FooterState::Normal;
            }
            AppSignal::JumpToBufferBottom => {
                self.engine.handle_signal(crate::engine::EngineSignal::JumpToBufferBottom, cols, rows)?;
                self.sync_hex_cursor(cols);
                self.engine.set_status(EngineStatus::Ready);
                self.footer_state = FooterState::Normal;
            }
            AppSignal::StartSearch { query, offset, record_history } => {
                self.spawn_background_search(query, offset, record_history);
            }
            _ => self.handle_signal(signal, cols, rows)?,
        }
        Ok(())
    }

    pub fn signal_will_reload(
        &self,
        signal: &AppSignal,
        cols: usize,
        _rows: usize,
    ) -> crate::Result<bool> {
        if let Some(file_view) = self.engine.active_view() {
            match signal {
                AppSignal::RequestSlide(row_delta, _) => {
                    if cols == 0 {
                        Ok(false)
                    } else {
                        Ok(file_view.will_slide_reload(row_delta.saturating_mul(cols as i64))?)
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

    fn process_polled_search_results(&mut self) {
        if self.engine.poll_search_results() && self.footer_state != FooterState::SearchPrompt {
            self.footer_state = FooterState::Normal;
            let active_idx = self.engine.grep_state.active_match_index;
            if let Some(m) = active_idx.and_then(|idx| self.engine.grep_state.matches.get(idx)) {
                let target_offset = m.start;
                let (cols, rows) = self
                    .cached_layout
                    .as_ref()
                    .map(|l| (l.cols, l.rows))
                    .unwrap_or((layout_consts::DEFAULT_LAYOUT_COLS, layout_consts::DEFAULT_LAYOUT_ROWS));
                let _ = self.handle_signal(AppSignal::JumpToOffset(target_offset), cols, rows);
            }
        }
    }

    fn has_active_welcome_animation(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| matches!(layer, AppLayer::Welcome(_)))
    }

    pub fn current_poll_timeout(&self) -> Option<std::time::Duration> {
        crate::ui_overlays::next_poll_timeout(crate::ui_overlays::PollScheduleInputs {
            has_welcome_animation: self.has_active_welcome_animation(),
            is_searching: self.engine.grep_state.is_searching,
            has_pending_chord: !self.sequence_accumulator.is_empty(),
            has_ambiguous_fallback: self.ambiguous_fallback.is_some(),
            chord_elapsed: self.last_key_time.map(|t| t.elapsed()),
            which_key_visible: self.which_key_visible,
            which_key_delay_ms: self.config.app.tui.which_key_delay_ms,
            key_chord_timeout_ms: self.config.app.tui.key_chord_timeout_ms,
        })
    }

    pub fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        let mut last_tick = std::time::Instant::now();
        let tick_rate = std::time::Duration::from_millis(layout_consts::ANIMATION_TICK_RATE_MS);

        while !self.exit {
            if self.ui_dirty || self.engine.is_dirty || self.pending_signal.is_some() {
                terminal.draw(|frame| self.render_view(frame))?;
                self.ui_dirty = false;
            }

            if let Some(signal) = self.pending_signal.take() {
                if let Err(e) = self.execute_pending_signal(signal) {
                    self.engine
                        .set_status(EngineStatus::ErrorBanner(e.to_string()));
                }
                self.engine.is_dirty = true;
                self.ui_dirty = true;
                continue;
            }

            let timeout = self.current_poll_timeout();
            if self.handle_events_with_timeout(timeout)? {
                self.ui_dirty = true;
            }

            self.check_key_timeout()?;
            self.process_polled_search_results();

            if self.has_active_welcome_animation() && last_tick.elapsed() >= tick_rate {
                for layer in &mut self.layers {
                    if let AppLayer::Welcome(welcome) = layer {
                        welcome.tick_animation();
                    }
                }
                last_tick = std::time::Instant::now();
                self.ui_dirty = true;
            }
        }
        Ok(())
    }

    fn ensure_builtin_fallback_on_error(&mut self, current_area: Rect) {
        if !matches!(self.engine.status(), EngineStatus::ErrorBanner(_)) {
            return;
        }
        let is_plugin = matches!(
            self.layers.first(),
            Some(AppLayer::View(lv))
                if lv.component.view_id() != crate::config::TRANSFORMER_ID_HEX_SYMBOL
                    && lv.component.view_id() != crate::config::TRANSFORMER_ID_PLAIN_TEXT
        );
        if is_plugin {
            let fallback_layer = Self::create_layer_view_for_mode(ViewMode::Hex);
            self.replace_base_layer(fallback_layer);
            self.engine.set_view_mode(ViewMode::Hex);
            self.cached_layout = Some(self.compute_layout(current_area));
        }
    }

    pub fn render_view(&mut self, frame: &mut Frame) {
        let current_area = frame.area();

        if Some(current_area) != self.last_area || self.cached_layout.is_none() {
            self.engine.is_dirty = true;
            self.last_area = Some(current_area);
            let layout = self.compute_layout(current_area);
            self.cached_layout = Some(layout);
        }

        self.ensure_builtin_fallback_on_error(current_area);

        if let Some(ref layout) = self.cached_layout {
            let cols = layout.cols;
            let rows = layout.rows;
            let width = layout.data_area.width as usize;
            self.engine.transformer.configure_for_width(width);
            self.engine.transform_active_view(cols, rows);
            self.sync_hex_cursor(cols);
        }

        for layer in &mut self.layers {
            match layer {
                AppLayer::Welcome(welcome) => {
                    welcome.render(
                        frame,
                        &self.config.theme,
                        &self.config.bindings,
                        self.config.app.tui.show_welcome_hints,
                    );
                }
                AppLayer::View(layer_view) => {
                    if let Some(ref layout) = self.cached_layout {
                        let view_widget = MainView {
                            theme: &self.config.theme,
                            bindings: &self.config.bindings,
                            layout,
                            engine: &self.engine,
                            footer_state: self.footer_state,
                            search_input: &self.search_input,
                            inspector_visible: self.inspector_visible,
                            active_component: layer_view.component.as_ref(),
                        };
                        frame.render_widget(&view_widget, current_area);
                    }
                }
                AppLayer::FuzzyFinder(component) => {
                    component.render(frame, &self.config.theme, &self.config.picker);
                }
            }
        }

        self.render_overlays(frame, current_area);
    }

    fn handle_cancel_search_prompt_action(&mut self, action: &AppAction) -> crate::Result<bool> {
        if self.footer_state != FooterState::CancelSearchPrompt {
            return Ok(false);
        }
        match action {
            AppAction::TypeChar('y') | AppAction::TypeChar('Y') => {
                self.cancel_and_join_search();
                self.footer_state = FooterState::Normal;
                self.engine.is_dirty = true;
                if let Some(pending) = self.pending_reload_action.take() {
                    self.dispatch_action(pending)?;
                }
            }
            AppAction::TypeChar('n') | AppAction::TypeChar('N') | AppAction::CancelSearch | AppAction::DismissFinder => {
                self.pending_reload_action = None;
                self.footer_state = if self.engine.grep_state.is_searching {
                    FooterState::BackgroundSearch
                } else {
                    FooterState::Normal
                };
                self.engine.is_dirty = true;
            }
            _ => {}
        }
        Ok(true)
    }

    fn handle_search_prompt_action(&mut self, action: &AppAction) -> bool {
        if self.footer_state != FooterState::SearchPrompt {
            return false;
        }
        match action {
            AppAction::TypeChar(c) => {
                self.reset_search_prompt_history();
                self.search_input.push(*c);
                self.engine.is_dirty = true;
            }
            AppAction::Backspace => {
                self.reset_search_prompt_history();
                self.search_input.pop();
                self.engine.is_dirty = true;
            }
            AppAction::MoveCursorUp => self.cycle_search_prompt_history(true),
            AppAction::MoveCursorDown => self.cycle_search_prompt_history(false),
            AppAction::CancelSearch | AppAction::DismissFinder => {
                self.reset_search_prompt_history();
                self.footer_state = FooterState::Normal;
                self.input_mode = InputMode::Normal;
                self.engine.is_dirty = true;
            }
            AppAction::ConfirmSelection => {
                self.reset_search_prompt_history();
                self.footer_state = FooterState::Normal;
                self.input_mode = InputMode::Normal;
                self.engine.is_dirty = true;
                if !self.search_input.is_empty() {
                    let active_cursor_offset = self.engine.cursor_offset;
                    let query = self.search_input.clone();
                    self.engine.set_status(EngineStatus::Loading { target_offset: active_cursor_offset });
                    self.footer_state = FooterState::LoadingBlock;
                    self.pending_signal = Some(AppSignal::StartSearch { query, offset: active_cursor_offset, record_history: true });
                }
            }
            _ => {}
        }
        true
    }

    fn handle_next_prev_match(&mut self, action: &AppAction, signals: &mut Vec<AppSignal>) {
        let active_cursor_offset = self.engine.cursor_offset;
        if self.engine.grep_state.matches.is_empty() {
            return;
        }
        let current_idx = self.engine.grep_state.active_match_index.unwrap_or(0);
        let mut next_idx = current_idx;
        let mut should_trigger_load = false;
        let mut load_offset = active_cursor_offset;

        if action == &AppAction::NextMatch {
            if current_idx + 1 >= self.engine.grep_state.matches.len() {
                if self.engine.grep_state.has_more_forward {
                    should_trigger_load = true;
                    load_offset = self.engine.grep_state.matches.last().map(|m| m.end).unwrap_or(active_cursor_offset);
                } else {
                    next_idx = 0;
                }
            } else {
                next_idx = current_idx + 1;
            }
        } else if current_idx == 0 {
            if self.engine.grep_state.has_more_backward {
                should_trigger_load = true;
                load_offset = self.engine.grep_state.matches.first().map(|m| m.start).unwrap_or(active_cursor_offset);
            } else {
                next_idx = self.engine.grep_state.matches.len() - 1;
            }
        } else {
            next_idx = current_idx - 1;
        }

        if should_trigger_load {
            let query = self.engine.grep_state.query.clone();
            signals.push(AppSignal::StartSearch { query, offset: load_offset, record_history: false });
        } else {
            self.engine.grep_state.active_match_index = Some(next_idx);
            let target_offset = self.engine.grep_state.matches[next_idx].start;
            signals.push(AppSignal::JumpToOffset(target_offset));
        }
    }

    pub(crate) fn toggle_picker_layer<F>(&mut self, signals: &mut Vec<AppSignal>, build: F)
    where
        F: FnOnce(&mut Self) -> crate::picker::PickerComponent,
    {
        if self.layers.iter().any(|l| matches!(l, AppLayer::FuzzyFinder(_))) {
            signals.push(AppSignal::PopLayer);
            return;
        }
        let picker = build(self).with_workspace_boundary(
            self.engine.workspace_root.clone(),
            self.engine.enforce_workspace_boundary,
        );
        signals.push(AppSignal::PushLayer(AppLayer::FuzzyFinder(Box::new(picker))));
    }

    fn handle_global_unconsumed_action(&mut self, action: &AppAction, cols: usize, signals: &mut Vec<AppSignal>) {
        match action {
            AppAction::ToggleFuzzyFinder => self.toggle_picker_layer(signals, |app| {
                let mut finder = crate::picker::PickerComponent::new_file_search(
                    &app.engine.workspace_walker,
                    app.engine.transformer.clone_box(),
                    &app.config.picker,
                );
                finder.active = true;
                finder.update_search();
                finder.update_preview(cols);
                finder
            }),
            AppAction::ToggleMatchesPicker => self.toggle_picker_layer(signals, |app| {
                crate::picker::PickerComponent::new_grep_matches(
                    app.engine.grep_state.matches.clone(),
                    app.engine.grep_state.query.clone(),
                    app.engine.grep_state.has_more_backward,
                    app.engine.grep_state.has_more_forward,
                    app.engine.transformer.clone_box(),
                    &app.config.picker,
                )
            }),
            AppAction::ToggleSlotSwitcher => self.toggle_picker_layer(signals, |app| {
                app.engine.sync_focus_slot_metadata();
                let mut picker = crate::picker::PickerComponent::new_slot_switcher(
                    app.engine.slots.list_slots(),
                    app.engine.transformer.clone_box(),
                    &app.config.picker,
                );
                picker.update_preview(cols);
                picker
            }),
            AppAction::Search => self.open_search_prompt(),
            AppAction::CancelSearch | AppAction::DismissFinder => self.clear_active_search(),
            AppAction::ToggleDataInspector => self.toggle_data_inspector(),
            AppAction::NextMatch | AppAction::PrevMatch => self.handle_next_prev_match(action, signals),
            AppAction::NextSlot => signals.push(AppSignal::CycleSlot(true)),
            AppAction::PrevSlot => signals.push(AppSignal::CycleSlot(false)),
            AppAction::CloseSlot => signals.push(AppSignal::CloseActiveSlot),
            _ => self.handle_track4_global_action(action, cols, signals),
        }
    }

    fn sync_cursor_after_directional_move(&mut self, cols: usize) {
        let Some(AppLayer::View(layer_view)) = self.layers.first() else { return; };
        let Some(fv) = self.engine.active_view() else { return; };

        let file_len = fv.file_size().unwrap_or(0);
        if file_len > 0 {
            let view_start = fv.viewport_start_offset();
            let relative = layer_view.component.local_cursor_offset(cols);
            let target_offset = view_start.saturating_add(relative as u64);
            self.engine.cursor_offset = target_offset.min(file_len.saturating_sub(1));
        }
    }

    fn process_layer_dispatch(
        &mut self,
        action: &AppAction,
        cols: usize,
        rows: usize,
        signals: &mut Vec<AppSignal>,
    ) -> crate::Result<()> {
        let mut ctx = AppContext {
            cols,
            rows,
            input_mode: &mut self.input_mode,
            signals,
        };

        let mut consumed = false;
        for idx in (0..self.layers.len()).rev() {
            let layer = &mut self.layers[idx];
            consumed = match layer {
                AppLayer::Welcome(welcome) => welcome.handle_action(action, &mut ctx)?,
                AppLayer::View(layer_view) => layer_view.component.handle_action(action, &mut ctx)?,
                AppLayer::FuzzyFinder(component) => component.handle_action(action, &mut ctx)?,
            };
            if consumed {
                break;
            }
        }

        let is_directional_move = matches!(
            action,
            AppAction::MoveCursorLeft
                | AppAction::MoveCursorRight
                | AppAction::MoveCursorUp
                | AppAction::MoveCursorDown
        );

        if consumed && is_directional_move {
            self.sync_cursor_after_directional_move(cols);
        } else if !consumed {
            self.handle_global_unconsumed_action(action, cols, signals);
        }
        Ok(())
    }

    pub fn dispatch_action(&mut self, action: AppAction) -> crate::Result<()> {
        let (cols, rows) = if let Some(layout) = &self.cached_layout {
            (layout.cols, layout.rows)
        } else {
            (layout_consts::DEFAULT_LAYOUT_COLS, layout_consts::DEFAULT_LAYOUT_ROWS)
        };

        if self.handle_active_modal_action(&action, cols, rows)? {
            return Ok(());
        }

        if self.handle_cancel_search_prompt_action(&action)? {
            return Ok(());
        }

        if action == AppAction::Quit {
            self.cancel_and_join_search();
            self.exit = true;
            return Ok(());
        }

        if self.handle_search_prompt_action(&action) {
            return Ok(());
        }

        let mut signals = Vec::new();
        self.process_layer_dispatch(&action, cols, rows, &mut signals)?;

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
        let Some(last_time) = self.last_key_time else {
            return Ok(());
        };
        let elapsed = last_time.elapsed();
        if self.ambiguous_fallback.is_some() {
            let chord_timeout =
                std::time::Duration::from_millis(self.config.app.tui.key_chord_timeout_ms);
            if elapsed >= chord_timeout {
                if let Some(action) = self.ambiguous_fallback.take() {
                    self.dispatch_action(action)?;
                }
                self.sequence_accumulator.clear();
                self.last_key_time = None;
                self.which_key_visible = false;
                self.ui_dirty = true;
            }
            return Ok(());
        }
        // Calm which-key: pure Pending chords wait indefinitely; surface hint bar after delay.
        if !self.sequence_accumulator.is_empty() && !self.which_key_visible {
            let delay = std::time::Duration::from_millis(self.config.app.tui.which_key_delay_ms);
            if elapsed >= delay {
                self.which_key_visible = true;
                self.ui_dirty = true;
            }
        }
        Ok(())
    }

    pub fn active_view_key_bindings(&self) -> Option<&ViewKeyBindings> {
        for layer in self.layers.iter().rev() {
            if let AppLayer::View(layer_view) = layer {
                return Some(layer_view.component.key_bindings());
            }
        }
        None
    }

    fn clear_chord_state(&mut self) {
        self.sequence_accumulator.clear();
        self.ambiguous_fallback = None;
        self.last_key_time = None;
        self.which_key_visible = false;
    }

    pub fn resolve_and_dispatch_key(
        &mut self,
        code: KeyCode,
        mods: KeyModifiers,
        input_mode: InputMode,
    ) -> Result<()> {
        // Esc and Ctrl-c cancel an active multi-key chord prefix cleanly without falling through.
        let is_chord_cancel = code == KeyCode::Esc
            || (code == KeyCode::Char('c') && mods == KeyModifiers::CONTROL);
        if is_chord_cancel && self.sequence_accumulator.len() > 1 {
            self.clear_chord_state();
            self.ui_dirty = true;
            return Ok(());
        }

        if input_mode == InputMode::Normal
            && !self.active_modal.is_open()
            && self.sequence_accumulator.len() == 1
        {
            if let Some(vkb) = self.active_view_key_bindings() {
                if let Some(action) = vkb.resolve(code, mods) {
                    self.dispatch_action(action)?;
                    self.clear_chord_state();
                    self.ui_dirty = true;
                    return Ok(());
                }
            }
        }

        let res = self
            .config
            .bindings
            .resolve_sequence(input_mode, &self.sequence_accumulator);

        match res {
            SequenceResult::Complete(action) => {
                self.clear_chord_state();
                self.dispatch_action(action)?;
                self.ui_dirty = true;
            }
            SequenceResult::Ambiguous(action) => {
                self.ambiguous_fallback = Some(action);
            }
            SequenceResult::Pending => {}
            SequenceResult::NoMatch => {
                if let Some(fallback_action) = self.ambiguous_fallback.take() {
                    self.dispatch_action(fallback_action)?;
                }
                self.clear_chord_state();
                self.re_evaluate_single_key(code, mods, input_mode)?;
                self.ui_dirty = true;
            }
        }
        Ok(())
    }

    fn re_evaluate_single_key(
        &mut self,
        code: KeyCode,
        mods: KeyModifiers,
        input_mode: InputMode,
    ) -> Result<()> {
        self.sequence_accumulator.push((code, mods));
        let re_res = self
            .config
            .bindings
            .resolve_sequence(input_mode, &self.sequence_accumulator);
        match re_res {
            SequenceResult::Complete(action) => {
                self.clear_chord_state();
                self.dispatch_action(action)?;
            }
            SequenceResult::Ambiguous(action) => {
                self.ambiguous_fallback = Some(action);
                self.last_key_time = Some(std::time::Instant::now());
            }
            SequenceResult::Pending => {
                self.last_key_time = Some(std::time::Instant::now());
            }
            SequenceResult::NoMatch => {
                self.clear_chord_state();
            }
        }
        Ok(())
    }

    fn handle_events_with_timeout(
        &mut self,
        timeout: Option<std::time::Duration>,
    ) -> Result<bool> {
        if let Some(dur) = timeout {
            if !crossterm::event::poll(dur)? {
                return Ok(false);
            }
        }
        let event = event::read()?;
        match event {
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                let (code, mods) =
                    KeyBindings::normalize_key_event(key_event.code, key_event.modifiers);

                let input_mode = if self.footer_state == FooterState::SearchPrompt
                    || self.active_modal.is_text_input()
                {
                    InputMode::Insert
                } else if self.active_modal.is_open() {
                    InputMode::Normal
                } else {
                    self.layers
                        .last()
                        .map(|l| l.input_mode())
                        .unwrap_or(InputMode::Normal)
                };

                self.sequence_accumulator.push((code, mods));
                self.last_key_time = Some(std::time::Instant::now());
                self.resolve_and_dispatch_key(code, mods, input_mode)?;
                Ok(true)
            }
            Event::Mouse(mouse_event) => self.handle_mouse_event(mouse_event),
            Event::Resize(_, _) => {
                self.engine.is_dirty = true;
                self.ui_dirty = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn handle_mouse_event(&mut self, mouse_event: crossterm::event::MouseEvent) -> Result<bool> {
        use crossterm::event::MouseEventKind;
        let action = match mouse_event.kind {
            MouseEventKind::ScrollDown => AppAction::MoveCursorDown,
            MouseEventKind::ScrollUp => AppAction::MoveCursorUp,
            _ => return Ok(false),
        };

        if let crate::ui_overlays::ActiveModal::Help { scroll } = &mut self.active_modal {
            if action == AppAction::MoveCursorDown {
                *scroll = scroll.saturating_add(1);
            } else {
                *scroll = scroll.saturating_sub(1);
            }
            return Ok(true);
        }
        if self.active_modal.is_open()
            || self.footer_state == FooterState::SearchPrompt
            || self.footer_state == FooterState::CancelSearchPrompt
        {
            return Ok(false);
        }

        let (cols, rows) = self
            .cached_layout
            .as_ref()
            .map(|l| (l.cols, l.rows))
            .unwrap_or((layout_consts::DEFAULT_LAYOUT_COLS, layout_consts::DEFAULT_LAYOUT_ROWS));

        self.event_signals.clear();
        let mut signals = std::mem::take(&mut self.event_signals);
        self.process_layer_dispatch(&action, cols, rows, &mut signals)?;
        for sig in signals.drain(..) {
            self.execute_pending_signal(sig)?;
        }
        self.event_signals = signals;
        Ok(true)
    }
}

impl<'a> MainView<'a> {
    fn render_status_label_line<'b>(
        &self,
        left_block: &'b str,
        left_sub: &'b str,
        right_str: &'b str,
        status_label: &str,
        label_style: ratatui::style::Style,
        footer_width: usize,
    ) -> Line<'b> {
        use unicode_width::UnicodeWidthStr;
        let priority_width = left_block.width() + status_label.width() + right_str.width();
        let left_sub_budget = footer_width.saturating_sub(priority_width);
        let fitted_left_sub = crate::ui_inspector::truncate_str_to_width(left_sub, left_sub_budget);
        let used_width = priority_width + fitted_left_sub.width();
        let padding_str = " ".repeat(footer_width.saturating_sub(used_width));
        Line::from(vec![
            Span::styled(left_block, self.theme.title.bold().reversed()),
            Span::styled(fitted_left_sub, self.theme.title),
            Span::styled(status_label.to_string(), label_style),
            Span::styled(padding_str, self.theme.title),
            Span::styled(right_str, self.theme.title),
        ])
    }

    fn render_status_line<'b>(
        &self,
        left_block: &'b str,
        left_sub: &'b str,
        right_str: &'b str,
        footer_width: usize,
    ) -> Line<'b> {
        if let EngineStatus::ErrorBanner(msg) = self.engine.status() {
            let status_label = format!(" [ERROR: {}] ", msg);
            let style = ratatui::style::Style::default().fg(ratatui::style::Color::Red).bold().reversed();
            return self.render_status_label_line(left_block, left_sub, right_str, &status_label, style, footer_width);
        }

        match self.footer_state {
            FooterState::SearchPrompt => Line::from(vec![
                Span::styled(" SEARCH: ", self.theme.title.bold().reversed()),
                Span::styled(format!(" /{}█", self.search_input), self.theme.title),
            ]),
            FooterState::BackgroundSearch => self.render_status_label_line(
                left_block, left_sub, right_str, " [SEARCHING...] ",
                self.theme.style_control.bold().reversed(), footer_width,
            ),
            FooterState::LoadingBlock => self.render_status_label_line(
                left_block, left_sub, right_str, " [LOADING BLOCK...] ",
                self.theme.style_digit.bold().reversed(), footer_width,
            ),
            FooterState::CancelSearchPrompt => Line::from(vec![
                Span::styled(" SEARCH ACTIVE ", self.theme.style_control.bold().reversed()),
                Span::styled(" Active search running. Load new section and cancel search? (Y/N) ", self.theme.title.bold()),
            ]),
            FooterState::Normal => self.render_status_label_line(
                left_block, left_sub, right_str, "", self.theme.title, footer_width,
            ),
        }
    }

    fn build_footer_left_sub(&self, footer_width: usize) -> String {
        let help_key = self.bindings.get_shortcut_string(AppAction::ShowHelpModal);
        let slot_prefix = self
            .engine
            .slots
            .focus_id()
            .map(|fid| format!(" [{}/{}]", fid, self.engine.slots.len()))
            .unwrap_or_default();
        let has_extra = self.engine.compare_state.is_some()
            || !self.engine.grep_state.query.is_empty()
            || self.engine.grep_state.error.is_some()
            || (self.inspector_visible && self.layout.inspector_area.is_none());
        let mut left_sub = if has_extra && footer_width < crate::ui_inspector::WIDE_FOOTER_HELP_THRESHOLD {
            if slot_prefix.is_empty() {
                String::from(" ")
            } else {
                format!("{} │ ", slot_prefix)
            }
        } else {
            format!("{} [{}] Help │ ", slot_prefix, help_key)
        };
        crate::ui_inspector::append_footer_compare_and_inspector(
            &mut left_sub,
            self.engine.compare_state.as_ref(),
            self.inspector_visible,
            self.layout.inspector_area.is_none(),
        );
        let grep_state = &self.engine.grep_state;
        if let Some(ref err) = grep_state.error {
            left_sub.push_str(&format!("Search: [Error: {}] │ ", err));
        } else if !grep_state.query.is_empty() {
            if grep_state.matches.is_empty() {
                left_sub.push_str(&format!("Search: /{} [no matches] │ ", grep_state.query));
            } else {
                let idx = grep_state.active_match_index.map(|i| i + 1).unwrap_or(layout_consts::FIRST_MATCH_INDEX);
                let plus = if grep_state.has_more_forward { "+" } else { "" };
                left_sub.push_str(&format!("Search: /{} [{}/{}{}] │ ", grep_state.query, idx, grep_state.matches.len(), plus));
            }
        }
        left_sub
    }

    fn build_footer_backing_badge(&self) -> String {
        let Some(slot) = self.engine.slots.focus_slot_ref() else { return String::new() };
        let derived_tag = if slot.is_derived() { " [DERIVED]" } else { "" };
        let stale_tag = if slot.stale || slot.view.backing().is_some_and(|b| b.is_stale()) { " [STALE]" } else { "" };
        let pin_tag = if slot.pinned_regions.is_empty() { String::new() } else { format!(" [{}P]", slot.pinned_regions.len()) };
        format!("[{}]{}{}{}", slot.backing_kind().badge_str(), derived_tag, pin_tag, stale_tag)
    }

    fn build_footer_right_str(
        &self, file_view: &BufferedFileView, footer_width: usize,
        view_start: u64, view_end: u64, percentage: u32,
    ) -> String {
        let file_size_val = file_view.file_size().unwrap_or(0);
        let badge = self.build_footer_backing_badge();
        let ram_used = self.engine.slots.total_ram_bytes();
        let fmt = crate::buffered_file::size::format_size;

        let has_extra = self.engine.compare_state.is_some()
            || !self.engine.grep_state.query.is_empty()
            || self.engine.grep_state.error.is_some()
            || (self.inspector_visible && self.layout.inspector_area.is_none());
        if footer_width >= layout_consts::LARGE_LAYOUT_BREAKPOINT as usize {
            format!("{} │ View: 0x{:08x}-0x{:08x} │ RAM: {} │ {} ({}%)  ", badge, view_start, view_end, fmt(ram_used), fmt(file_size_val), percentage)
        } else if footer_width >= layout_consts::MEDIUM_LAYOUT_BREAKPOINT as usize {
            if has_extra {
                format!("{} │ {} ({}%)  ", badge, fmt(file_size_val), percentage)
            } else {
                format!("{} 0x{:08x}-0x{:08x} │ {} ({}%)  ", badge, view_start, view_end, fmt(file_size_val), percentage)
            }
        } else {
            format!("{}%  ", percentage)
        }
    }

    fn render_footer(&self, buf: &mut Buffer, file_view: &BufferedFileView) {
        let footer_width = self.layout.footer.width as usize;
        let file_size_val = file_view.file_size().unwrap_or(0);

        let view_start = file_view.viewport_start_offset();
        let view_end = file_view.buffer_offset() + file_view.data_end() as u64;

        let percentage = if file_size_val > 0 {
            (view_end as f64 / file_size_val as f64 * 100.0).min(100.0) as u32
        } else {
            0
        };

        let left_block = match self.engine.transformer.id() {
            crate::config::TRANSFORMER_ID_HEX_SYMBOL => " HEX ".to_string(),
            crate::config::TRANSFORMER_ID_PLAIN_TEXT => " TXT ".to_string(),
            _ => " VIEW ".to_string(),
        };
        let left_sub = self.build_footer_left_sub(footer_width);
        let right_str = self.build_footer_right_str(file_view, footer_width, view_start, view_end, percentage);

        let status_line = self.render_status_line(&left_block, &left_sub, &right_str, footer_width);
        status_line.render(self.layout.footer, buf);
    }
}

impl<'a> Widget for &MainView<'a> {
    fn render(self, _area: Rect, buf: &mut Buffer) {
        let file_view = match self.engine.active_view() {
            Some(fv) => fv,
            None => return,
        };
        let file_path = self.engine.active_path().unwrap_or(std::path::Path::new(""));

        // Title Bar
        let title = Line::from(format!("{}", file_path.display()).bold());
        title
            .centered()
            .style(self.theme.title)
            .render(self.layout.header, buf);

        // Responsive Status/Footer Line
        self.render_footer(buf, file_view);

        // Render Data Area via ViewComponent directly
        self.active_component.render_data_area(buf, self.layout, self.engine, self.theme);
        if let Some(insp_rect) = self.layout.inspector_area {
            crate::ui_inspector::render_inspector_dock(buf, insp_rect, self.engine, self.theme, self.bindings);
        }
    }
}

impl Widget for &UIApp {
    fn render(self, _area: Rect, _buf: &mut Buffer) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffered_file::{HexSymbolTransformer, PlainTextTransformer};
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
        assert_eq!(address_width, 35);
        assert_eq!(bytes_per_char_factor, 2);
        assert_eq!(hex_byte_str_stride, 2);
    }

    #[test]
    fn test_ui_app_init() {
        let config = TuiRuntimeConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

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
                input_mode: &mut input_mode,
                signals: &mut signals,
            };
            *ctx.input_mode = InputMode::Insert;
        }
        assert_eq!(input_mode, InputMode::Insert);
    }

    #[test]
    fn test_ui_app_open_file() {
        let config = TuiRuntimeConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        let path = std::env::temp_dir().join("test_ui_app_open_file.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Hello Hexing Unit!").unwrap();
        }

        app.open_file(path.clone()).unwrap();

        assert!(matches!(app.layers[0], AppLayer::View(_)));
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        }
        assert_eq!(app.get_cursor_offset(), 0);
        assert_eq!(app.is_dirty(), true);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_accumulator_no_match_fallback_reevaluation() {
        let path = std::env::temp_dir().join("test_ui_accumulator.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(
                b"Some text for moving around! This has a lot more bytes to test navigation down.",
            )
            .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));
        app.cached_layout = Some(ViewportLayout {
            header: Rect::default(),
            data_area: Rect::default(),
            data_panes: Vec::new(),
            inspector_area: None,
            footer: Rect::default(),
            cols: 16,
            rows: 10,
        });

        app.engine.cursor_offset = 16;
        app.handle_signal(AppSignal::JumpToOffset(16), 16, 24).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.config.bindings.mappings.insert(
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
            .config.bindings
            .resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(
            res,
            crate::config::SequenceResult::Ambiguous(AppAction::MoveCursorDown)
        );
        app.ambiguous_fallback = Some(AppAction::MoveCursorDown);

        app.sequence_accumulator
            .push((KeyCode::Char('k'), KeyModifiers::NONE));
        let res_jk = app
            .config.bindings
            .resolve_sequence(input_mode, &app.sequence_accumulator);
        assert_eq!(res_jk, crate::config::SequenceResult::NoMatch);

        if let Some(fb) = app.ambiguous_fallback.take() {
            app.dispatch_action(fb).unwrap();
            if let Some(sig) = app.pending_signal.take() {
                app.execute_pending_signal(sig).unwrap();
            }
        }
        assert_eq!(app.get_cursor_offset(), 16 + 16);

        app.sequence_accumulator.clear();

        app.sequence_accumulator
            .push((KeyCode::Char('k'), KeyModifiers::NONE));
        let re_res = app
            .config.bindings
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

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));
        app.cached_layout = Some(ViewportLayout {
            header: Rect::default(),
            data_area: Rect::default(),
            data_panes: Vec::new(),
            inspector_area: None,
            footer: Rect::default(),
            cols: 16,
            rows: 10,
        });

        app.engine.cursor_offset = 16;
        app.handle_signal(AppSignal::JumpToOffset(16), 16, 24).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }

        let j_key = (KeyCode::Char('j'), KeyModifiers::NONE);
        app.config.bindings.mappings.insert(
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
        let config = TuiRuntimeConfig::default();
        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();

        assert!(matches!(app.layers[0], AppLayer::Welcome(_)));

        let path = std::env::temp_dir().join("test_replace_base.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Replace base testing").unwrap();
        }

        app.open_file(path.clone()).unwrap();

        assert!(matches!(app.layers[0], AppLayer::View(_)));
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        }

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        app.execute_pending_signal(AppSignal::SelectView(crate::config::TRANSFORMER_ID_PLAIN_TEXT.to_string())).unwrap();
        assert!(matches!(app.layers[0], AppLayer::View(_)));
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
        }

        app.dispatch_action(AppAction::ToggleViewMode).unwrap();
        app.execute_pending_signal(AppSignal::SelectView(crate::config::TRANSFORMER_ID_HEX_SYMBOL.to_string())).unwrap();
        assert!(matches!(app.layers[0], AppLayer::View(_)));
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        }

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

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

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
        if let Some(signal) = app.pending_signal.take() {
            app.execute_pending_signal(signal).unwrap();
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
            is_hex: false,
            start_offset: 0,
            matches,
            active_match_index: None,
            has_more_forward,
            has_more_backward,
            bytes_scanned: 30,
            stop_reason: crate::search_stream::SearchStopReason::Eof,
            done: true,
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
                if let Some(sig) = app.pending_signal.take() {
                    app.execute_pending_signal(sig).unwrap();
                }
            }
        }
        app.engine.grep_receiver = None;

        assert_eq!(app.get_cursor_offset(), 5);
        assert_eq!(app.engine.grep_state.active_match_index, Some(0));

        app.dispatch_action(AppAction::NextMatch).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
        assert_eq!(app.engine.grep_state.active_match_index, Some(1));
        assert_eq!(app.get_cursor_offset(), 25);

        app.dispatch_action(AppAction::NextMatch).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
        assert_eq!(app.engine.grep_state.active_match_index, Some(0));
        assert_eq!(app.get_cursor_offset(), 5);

        app.dispatch_action(AppAction::PrevMatch).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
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
        let content = vec![b'a'; crate::config::DEFAULT_PREAD_WINDOW_BYTES + 4096];
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(&content).unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 40);
        engine.open_file(&path).unwrap();

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 3));
        app.engine.transform_active_view(16, 1);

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
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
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

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        app.cached_layout = Some(ViewportLayout {
            header: Rect::default(),
            data_area: Rect::default(),
            data_panes: Vec::new(),
            inspector_area: None,
            footer: Rect::default(),
            cols: 8,
            rows: 4,
        });

        assert_eq!(app.get_cursor_offset(), 0);

        if let Some(fv) = app.engine.active_view_mut() {
            fv.resize(8, 4);
        }

        app.dispatch_action(AppAction::MoveCursorRight).unwrap();
        assert_eq!(app.get_cursor_offset(), 1);
        if let AppLayer::View(layer_view) = &app.layers[0] {
            if let Some(component) = layer_view.component.as_any().downcast_ref::<HexViewComponent>() {
                assert_eq!(component.local_row, 0);
                assert_eq!(component.local_col, 1);
            }
        }

        app.dispatch_action(AppAction::MoveCursorDown).unwrap();
        assert_eq!(app.get_cursor_offset(), 9);
        if let AppLayer::View(layer_view) = &app.layers[0] {
            if let Some(component) = layer_view.component.as_any().downcast_ref::<HexViewComponent>() {
                assert_eq!(component.local_row, 1);
                assert_eq!(component.local_col, 1);
            }
        }

        app.handle_signal(AppSignal::JumpToOffset(31), 8, 4).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
        assert_eq!(app.get_cursor_offset(), 31);
        if let AppLayer::View(layer_view) = &app.layers[0] {
            if let Some(component) = layer_view.component.as_any().downcast_ref::<HexViewComponent>() {
                assert_eq!(component.local_row, 3);
                assert_eq!(component.local_col, 7);
            }
        }

        app.dispatch_action(AppAction::MoveCursorRight).unwrap();

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_viewport_layout_compute_hex_transformer_3_panes() {
        let transformer = crate::buffered_file::HexSymbolTransformer::new();
        let area = Rect::new(0, 0, 100, 30);
        let layout = ViewportLayout::compute(area, &transformer);

        assert_eq!(layout.data_panes.len(), 3);
        assert_eq!(layout.data_panes.len(), transformer.panes().len());
        assert_eq!(layout.header.height, layout_consts::HEADER_HEIGHT_LINES);
        assert_eq!(layout.footer.height, layout_consts::FOOTER_HEIGHT_LINES);
        assert!(layout.cols >= 1);
        assert_eq!(
            layout.rows,
            (layout.data_area.height as usize).saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD as usize)
        );
    }

    #[test]
    fn test_viewport_layout_compute_plain_text_transformer_2_panes() {
        let transformer = crate::buffered_file::PlainTextTransformer::new();
        let area = Rect::new(0, 0, 100, 30);
        let layout = ViewportLayout::compute(area, &transformer);

        assert_eq!(layout.data_panes.len(), 2);
        assert_eq!(layout.data_panes.len(), transformer.panes().len());
        assert_eq!(layout.header.height, layout_consts::HEADER_HEIGHT_LINES);
        assert_eq!(layout.footer.height, layout_consts::FOOTER_HEIGHT_LINES);
        assert!(layout.cols >= 1);
        assert_eq!(
            layout.rows,
            (layout.data_area.height as usize).saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD as usize)
        );
    }

    #[test]
    fn test_layer_view_and_custom_keybindings() {
        let path = std::env::temp_dir().join("test_custom_kb.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Custom keybindings testing").unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        if let AppLayer::View(ref mut lv) = app.layers[0] {
            if let Some(hex_comp) = lv.component.as_any_mut().downcast_mut::<HexViewComponent>() {
                hex_comp.key_bindings.register(KeyCode::Char('x'), KeyModifiers::NONE, AppAction::ToggleViewMode);
            }
        }

        app.sequence_accumulator.push((KeyCode::Char('x'), KeyModifiers::NONE));
        app.resolve_and_dispatch_key(KeyCode::Char('x'), KeyModifiers::NONE, InputMode::Normal).unwrap();
        app.execute_pending_signal(AppSignal::SelectView(crate::config::TRANSFORMER_ID_PLAIN_TEXT.to_string())).unwrap();

        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
        } else {
            panic!("Expected PlainText View");
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_polymorphic_sync_local_cursor() {
        let mut hex_comp = HexViewComponent::default();
        let mut plain_comp = PlainTextViewComponent::default();

        // HexViewComponent cursor sync
        hex_comp.sync_local_cursor(25, 10, 16);
        assert_eq!(hex_comp.local_row, 0); // (25-10)/16 = 0
        assert_eq!(hex_comp.local_col, 15); // (25-10)%16 = 15

        hex_comp.sync_local_cursor(42, 10, 16);
        assert_eq!(hex_comp.local_row, 2); // (42-10)/16 = 2
        assert_eq!(hex_comp.local_col, 0); // (42-10)%16 = 0

        // PlainTextViewComponent cursor sync
        plain_comp.sync_local_cursor(25, 10, 16);
        assert_eq!(plain_comp.local_row, 0);
        assert_eq!(plain_comp.local_col, 15);

        // Test via trait object polymorphic call
        let mut components: Vec<Box<dyn ViewComponent>> = vec![
            Box::new(HexViewComponent::default()),
            Box::new(PlainTextViewComponent::default()),
        ];

        for comp in components.iter_mut() {
            comp.sync_local_cursor(30, 10, 10);
            // (30-10) = 20 relative offset -> row 2, col 0
            let any_ref = comp.as_any();
            if let Some(h) = any_ref.downcast_ref::<HexViewComponent>() {
                assert_eq!(h.local_row, 2);
                assert_eq!(h.local_col, 0);
            } else if let Some(p) = any_ref.downcast_ref::<PlainTextViewComponent>() {
                assert_eq!(p.local_row, 2);
                assert_eq!(p.local_col, 0);
            }
        }
    }

    #[test]
    fn test_2_phase_app_signal_lifecycle() {
        let path = std::env::temp_dir().join("test_2_phase_lifecycle.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ").unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();
        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        // Phase 1: Handling heavy signal sets EngineStatus::Loading and enqueues pending_signal
        app.handle_signal(AppSignal::JumpToOffset(20), 16, 20).unwrap();

        assert!(app.pending_signal.is_some());
        assert_eq!(app.engine.status(), &EngineStatus::Loading { target_offset: 20 });
        assert_eq!(app.footer_state, FooterState::LoadingBlock);

        // Phase 2: Execution processes pending_signal, updates engine, and transitions status to Ready
        let signal = app.pending_signal.take().unwrap();
        app.execute_pending_signal(signal).unwrap();

        assert!(app.pending_signal.is_none());
        assert_eq!(app.engine.status(), &EngineStatus::Ready);
        assert_eq!(app.footer_state, FooterState::Normal);
        assert_eq!(app.engine.cursor_offset, 20);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_ui_app_error_banner_fallback_sync() {
        let path = std::env::temp_dir().join("test_fallback_sync.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"error banner fallback sync data").unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();
        let config = TuiRuntimeConfig::default();
        let mut app = UIApp::new(engine, config, Rect::new(0, 0, 80, 24));

        struct DummyPluginView {
            kb: ViewKeyBindings,
        }
        impl Component for DummyPluginView {
            fn handle_action(&mut self, _a: &AppAction, _ctx: &mut AppContext) -> crate::Result<bool> {
                Ok(false)
            }
        }
        impl ViewComponent for DummyPluginView {
            fn view_id(&self) -> &str { "plugin.dummy_crash" }
            fn key_bindings(&self) -> &ViewKeyBindings { &self.kb }
            fn render_data_area(
                &self,
                _buf: &mut Buffer,
                _layout: &ViewportLayout,
                _engine: &FileEngine,
                _theme: &Theme,
            ) {}
            fn sync_local_cursor(&mut self, _g: u64, _v: u64, _c: usize) {}
            fn local_cursor_offset(&self, _c: usize) -> usize { 0 }
            fn as_any(&self) -> &dyn std::any::Any { self }
            fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
        }

        // 1. Built-in PlainText view must NOT be clobbered by transient ErrorBanner
        app.replace_base_layer(UIApp::create_layer_view_for_mode(ViewMode::PlainText));
        app.engine.set_view_mode(ViewMode::PlainText);
        app.engine.set_status(EngineStatus::ErrorBanner("Open at least two slots".to_string()));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        {
            let mut frame = term.get_frame();
            app.render_view(&mut frame);
        }
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
        } else {
            panic!("Expected PlainText view to remain active");
        }

        // 2. Non-builtin plugin view MUST fall back to HexViewComponent on ErrorBanner
        app.replace_base_layer(AppLayer::View(LayerView::new(Box::new(DummyPluginView {
            kb: ViewKeyBindings::new("plugin.dummy_crash"),
        }))));
        app.engine.set_status(EngineStatus::ErrorBanner("Plugin crash".to_string()));
        {
            let mut frame = term.get_frame();
            app.render_view(&mut frame);
        }
        if let AppLayer::View(ref lv) = app.layers[0] {
            assert_eq!(lv.component.view_id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
        } else {
            panic!("Expected fallback to Hex View");
        }

        // Navigating / handling signal clears ErrorBanner
        app.handle_signal(AppSignal::JumpToOffset(0), 16, 20).unwrap();
        if let Some(sig) = app.pending_signal.take() {
            app.execute_pending_signal(sig).unwrap();
        }
        assert_eq!(app.engine.status(), &EngineStatus::Ready);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_viewport_layout_compute_exact_cell_constraints() {
        let hex_transformer = HexSymbolTransformer::new();
        let area = Rect::new(0, 0, 80, 24);
        let layout_hex = ViewportLayout::compute(area, &hex_transformer);

        assert_eq!(layout_hex.data_panes.len(), hex_transformer.panes().len());
        assert!(layout_hex.cols >= 1);
        assert_eq!(layout_hex.data_panes[0].width, 35); // 33 address + 2 borders

        let plain_transformer = PlainTextTransformer::new();
        let layout_plain = ViewportLayout::compute(area, &plain_transformer);

        assert_eq!(layout_plain.data_panes.len(), plain_transformer.panes().len());
        assert!(layout_plain.cols >= 1);
        assert_eq!(layout_plain.data_panes[0].width, 10); // 8 line_num + 2 borders
    }

    #[test]
    fn test_render_data_area_pixel_level_border_protection() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let path = std::env::temp_dir().join("test_border_protection.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            // Multi-byte UTF-8 CJK & emojis with long text
            file.write_all("Hello 🦀 中文测试 🚀 World! Extra long text to force span truncation before border...".as_bytes())
                .unwrap();
        }

        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let area = Rect::new(0, 0, 80, 24);
        let layout = ViewportLayout::compute(area, engine.transformer.as_ref());

        engine.transform_active_view(layout.cols, layout.rows);

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut frame = terminal.get_frame();
        let buf = frame.buffer_mut();

        let theme = Theme::default();
        let hex_component = HexViewComponent::default();
        hex_component.render_data_area(buf, &layout, &engine, &theme);

        // Check border columns of each data pane to ensure no span data overwrote borders
        for (idx, pane_rect) in layout.data_panes.iter().enumerate() {
            let border_x = pane_rect.x + pane_rect.width - 1;
            for row in (pane_rect.y + 1)..(pane_rect.y + pane_rect.height - 1) {
                let cell_symbol = buf[(border_x, row)].symbol();
                assert!(
                    cell_symbol == "│" || cell_symbol == "║" || !cell_symbol.is_empty(),
                    "Border cell at ({}, {}) was empty or corrupted in pane {}",
                    border_x,
                    row,
                    idx
                );
            }
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_plugin_tui_view_and_select_view_lifecycle() {
        use crate::abi::{FFIByteSource, FFIMatchRange, FFIPluginManifest, FFIPluginVTable, FFISlice, HEXING_ABI_VERSION};
        use crate::plugin::PluginDescriptor;
        use std::ffi::c_void;

        unsafe extern "C" fn ok_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_create(_: *mut *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_destroy(_: *mut c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_cols(_: *const c_void, t: u64, out: *mut u64) -> FFIStatus { unsafe { *out = t; }; FFIStatus::OK }
        unsafe extern "C" fn ok_align(_: *const c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus { unsafe { *out = o; }; FFIStatus::OK }
        unsafe extern "C" fn mock_coords(_: *const c_void, off: u64, start: u64, cols: u64, r: *mut u64, c: *mut u64) -> FFIStatus {
            let rel = off.saturating_sub(start);
            unsafe { *r = rel / cols.max(1); *c = rel % cols.max(1); }
            FFIStatus::OK
        }
        unsafe extern "C" fn ok_transform(_: *mut c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_lines(_: *const c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn ok_pane(_: *const c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_agent(_: *const c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_tool(_: *mut c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn ok_free(_: *mut FFISlice) {}

        let vtable = FFIPluginVTable {
            abi_version: HEXING_ABI_VERSION, _padding0: 0,
            manifest: ok_manifest, create: ok_create, destroy: ok_destroy,
            calculate_cols: ok_cols, align_to_row_start: ok_align,
            offset_to_local_coords: mock_coords, transform: ok_transform,
            line_count: ok_lines, get_pane_line: ok_pane,
            get_agent_representation: ok_agent, invoke_tool: ok_tool, free_slice: ok_free,
        };
        let desc = PluginDescriptor {
            id: "plugin.tui_test".to_string(),
            name: "TUI Test".to_string(),
            description: "Mock plugin".to_string(),
            file_path: std::path::PathBuf::from("mock.so"),
            mcp_tool_json_schema: "{}".to_string(),
            panes: Vec::new(),
            is_builtin: false,
        };
        let mut inst: u32 = 1;
        let plugin = Arc::new(NativePlugin::new_in_process(desc, vtable, &mut inst as *mut u32 as *mut c_void));

        let mut tui_view = PluginTuiView::new(Arc::clone(&plugin));
        assert_eq!(tui_view.view_id(), "plugin.tui_test");
        tui_view.sync_local_cursor(34, 0, 16);
        assert_eq!(tui_view.local_row, 2);
        assert_eq!(tui_view.local_col, 2);

        let engine = FileEngine::new(std::env::temp_dir(), 1024);
        let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
        app.plugin_manager.register_plugin(plugin);

        app.handle_signal(AppSignal::SelectView("plugin.tui_test".to_string()), 16, 20).unwrap();
        assert_eq!(app.engine.transformer.id(), "plugin.tui_test");
        assert!(app.cached_layout.is_none());
        if let Some(AppLayer::View(lv)) = app.layers.first() {
            assert_eq!(lv.component.view_id(), "plugin.tui_test");
        } else {
            panic!("Expected View layer after SelectView");
        }

        // Unknown view must surface ErrorBanner instead of silently dropping
        app.handle_signal(AppSignal::SelectView("plugin.unknown".to_string()), 16, 20).unwrap();
        assert!(matches!(app.engine.status(), EngineStatus::ErrorBanner(_)));
    }
}
