

use crate::buffered_file::{BufferedFileView, ViewTransformer};
use crate::config::{AppAction, PickerConfig, Theme};
use crate::ui::{AppContext, AppSignal, Component};
use fff_search::SharedFilePicker;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewMode {
    Hex,
    PlainText,
    #[default]
    AutoDetect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerItem {
    File {
        path: PathBuf,
        relative_display: String,
    },
    GrepMatch(crate::search::GrepMatch),
    View {
        id: String,
        name: String,
    },
    Slot(crate::slots::SlotMetadata),
}

impl PickerItem {
    /// Returns the filesystem path of the item if it represents a file or file match.
    pub fn target_path(&self, base_dir: &Path) -> Option<PathBuf> {
        match self {
            PickerItem::File { path, .. } => Some(base_dir.join(path)),
            PickerItem::GrepMatch(m) => Some(m.file_path.clone()),
            PickerItem::View { .. } => None,
            PickerItem::Slot(meta) => Some(meta.path.clone()),
        }
    }

    /// Renders custom preview metadata for non-file items (e.g. View plugins).
    pub fn render_custom_preview(&self, frame: &mut Frame, theme: &Theme, rect: Rect) {
        if let PickerItem::View { id, name } = self {
            let lines = vec![
                Line::from(vec![
                    Span::styled("View Name: ", theme.title.bold()),
                    Span::styled(name, theme.style_other),
                ]),
                Line::from(vec![
                    Span::styled("Identifier: ", theme.title.bold()),
                    Span::styled(id, theme.style_null.italic()),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "Press Enter to activate this view transformer.",
                    theme.title.bold(),
                )),
            ];
            let paragraph = Paragraph::new(lines);
            frame.render_widget(paragraph, rect);
        }
    }

    /// Returns the text preview shown in the search result list pane.
    pub fn display_string(&self) -> String {
        match self {
            PickerItem::File {
                relative_display, ..
            } => relative_display.clone(),
            PickerItem::GrepMatch(m) => {
                format!("[0x{:08x}] {}", m.start, m.preview.trim())
            }
            PickerItem::View { id, name } => {
                format!("{} ({})", name, id)
            }
            PickerItem::Slot(meta) => {
                let focus_mark = if meta.focused { "*" } else { " " };
                let stale_mark = if meta.stale { " [STALE]" } else { "" };
                let file_name = meta
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(String::from)
                    .unwrap_or_else(|| meta.path.display().to_string());
                format!(
                    "{}[{}] [{}]{} {} @ 0x{:08x}",
                    focus_mark,
                    meta.id,
                    meta.backing.badge_str(),
                    stale_mark,
                    file_name,
                    meta.cursor_offset
                )
            }
        }
    }

    /// Returns the exact byte boundaries to highlight inside the live preview pane.
    pub fn highlight_range(&self) -> Option<(u64, u64)> {
        match self {
            PickerItem::File { .. } | PickerItem::View { .. } | PickerItem::Slot(_) => None,
            PickerItem::GrepMatch(m) => Some((m.start, m.end)),
        }
    }

    /// Returns true if the item is a page boundary sentinel.
    pub fn is_sentinel(&self) -> bool {
        match self {
            PickerItem::File {
                relative_display, ..
            } => {
                relative_display.contains("Load Previous") || relative_display.contains("Load Next")
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    FileSearch,
    GrepMatches,
    ViewSwitcher,
    SlotSwitcher,
}

pub struct PickerComponent {
    pub query: String,
    pub cursor: usize,
    pub items: Vec<PickerItem>,
    pub all_items: Vec<PickerItem>,
    pub mode: PickerMode,
    pub active: bool,
    pub preview_mode: PreviewMode,
    pub preview_path: Option<PathBuf>,
    pub last_preview_key: Option<(PathBuf, u64)>,
    pub preview_view: Option<BufferedFileView>,
    pub preview_transformer: Box<dyn ViewTransformer>,
    pub file_picker: Option<SharedFilePicker>,
    pub has_more_backward: bool,
    pub has_more_forward: bool,
    pub config: PickerConfig,
    pub workspace_root: Option<PathBuf>,
    pub enforce_workspace_boundary: bool,
}

impl PickerComponent {
    pub fn new_file_search(
        shared_picker: SharedFilePicker,
        transformer: Box<dyn ViewTransformer>,
        config: &PickerConfig,
    ) -> Self {
        let mut s = Self {
            query: String::new(),
            cursor: 0,
            items: Vec::new(),
            all_items: Vec::new(),
            mode: PickerMode::FileSearch,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            last_preview_key: None,
            preview_view: None,
            preview_transformer: transformer,
            file_picker: Some(shared_picker),
            has_more_backward: false,
            has_more_forward: false,
            config: config.clone(),
            workspace_root: None,
            enforce_workspace_boundary: true,
        };
        s.update_search();
        s
    }

    pub fn new_grep_matches(
        matches: Vec<crate::search::GrepMatch>,
        query: String,
        has_more_backward: bool,
        has_more_forward: bool,
        transformer: Box<dyn ViewTransformer>,
        config: &PickerConfig,
    ) -> Self {
        let mut items = Vec::new();
        if has_more_backward {
            items.push(PickerItem::File {
                path: PathBuf::new(),
                relative_display: "▲ Load Previous".to_string(),
            });
        }
        for m in matches {
            items.push(PickerItem::GrepMatch(m));
        }
        if has_more_forward {
            items.push(PickerItem::File {
                path: PathBuf::new(),
                relative_display: "▼ Load Next".to_string(),
            });
        }

        Self {
            query,
            cursor: if has_more_backward { 1 } else { 0 },
            items: items.clone(),
            all_items: items,
            mode: PickerMode::GrepMatches,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            last_preview_key: None,
            preview_view: None,
            preview_transformer: transformer,
            file_picker: None,
            has_more_backward,
            has_more_forward,
            config: config.clone(),
            workspace_root: None,
            enforce_workspace_boundary: true,
        }
    }

    pub fn new_view_switcher(
        available_views: &[crate::plugin::PluginDescriptor],
        transformer: Box<dyn ViewTransformer>,
        config: &PickerConfig,
    ) -> Self {
        let items: Vec<PickerItem> = available_views
            .iter()
            .map(|desc| PickerItem::View {
                id: desc.id.clone(),
                name: desc.name.clone(),
            })
            .collect();

        Self {
            query: String::new(),
            cursor: 0,
            items: items.clone(),
            all_items: items,
            mode: PickerMode::ViewSwitcher,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            last_preview_key: None,
            preview_view: None,
            preview_transformer: transformer,
            file_picker: None,
            has_more_backward: false,
            has_more_forward: false,
            config: config.clone(),
            workspace_root: None,
            enforce_workspace_boundary: true,
        }
    }

    pub fn new_slot_switcher(
        slots: Vec<crate::slots::SlotMetadata>,
        transformer: Box<dyn ViewTransformer>,
        config: &PickerConfig,
    ) -> Self {
        let items: Vec<PickerItem> = slots.into_iter().map(PickerItem::Slot).collect();
        Self {
            query: String::new(),
            cursor: 0,
            items: items.clone(),
            all_items: items,
            mode: PickerMode::SlotSwitcher,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            last_preview_key: None,
            preview_view: None,
            preview_transformer: transformer,
            file_picker: None,
            has_more_backward: false,
            has_more_forward: false,
            config: config.clone(),
            workspace_root: None,
            enforce_workspace_boundary: true,
        }
    }

    /// Configures the workspace boundary enforced when loading live file previews.
    pub fn with_workspace_boundary(mut self, root: PathBuf, enforce: bool) -> Self {
        self.workspace_root = Some(root);
        self.enforce_workspace_boundary = enforce;
        self
    }

    pub fn update_search(&mut self) {
        if self.mode == PickerMode::FileSearch {
            if let Some(ref shared_picker) = self.file_picker
                && let Ok(picker_guard) = shared_picker.read()
                && let Some(ref p) = *picker_guard
            {
                let parser = fff_search::QueryParser::default();
                let query = parser.parse(&self.query);
                let search_results = p.fuzzy_search(
                    &query,
                    None,
                    fff_search::FuzzySearchOptions {
                        max_threads: 0,
                        current_file: None,
                        pagination: fff_search::PaginationArgs {
                            offset: 0,
                            limit: crate::config::DEFAULT_FUZZY_SEARCH_LIMIT,
                        },
                        ..Default::default()
                    },
                );
                self.items = search_results
                    .items
                    .iter()
                    .map(|item| PickerItem::File {
                        path: PathBuf::from(item.relative_path(p)),
                        relative_display: item.relative_path(p),
                    })
                    .collect();
                self.cursor = if self.items.is_empty() {
                    0
                } else {
                    self.cursor.min(self.items.len() - 1)
                };
            }
        } else {
            let query_str = self.query.trim();
            if query_str.is_empty() {
                self.items = self.all_items.clone();
            } else {
                let mut scored_items: Vec<(u32, PickerItem)> = Vec::new();
                for item in &self.all_items {
                    let disp = item.display_string();
                    if let Some(score) = crate::search::fuzzy_match_score(query_str, &disp) {
                        scored_items.push((score, item.clone()));
                    }
                }
                scored_items.sort_by_key(|a| std::cmp::Reverse(a.0));
                self.items = scored_items.into_iter().map(|(_, item)| item).collect();
            }
            self.cursor = if self.items.is_empty() {
                0
            } else {
                self.cursor.min(self.items.len().saturating_sub(1))
            };
        }
    }

    pub fn update_preview(&mut self, cols: usize) {
        let selected_item = match self.items.get(self.cursor) {
            Some(item) => item,
            None => {
                self.preview_view = None;
                self.preview_path = None;
                self.last_preview_key = None;
                return;
            }
        };

        if selected_item.is_sentinel() {
            self.preview_view = None;
            self.preview_path = None;
            self.last_preview_key = None;
            return;
        }

        let mut base_path = self
            .workspace_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("."));
        if let Some(ref shared_picker) = self.file_picker
            && let Ok(picker_guard) = shared_picker.read()
            && let Some(ref p) = *picker_guard
        {
            base_path = p.base_path().to_path_buf();
        }
        let full_path = match selected_item.target_path(&base_path) {
            Some(path) => path,
            None => {
                self.preview_view = None;
                self.preview_path = None;
                self.last_preview_key = None;
                return;
            }
        };

        if full_path.is_dir() {
            self.preview_view = None;
            self.preview_path = Some(full_path);
            self.last_preview_key = None;
            return;
        }

        let load_offset = match selected_item {
            PickerItem::GrepMatch(m) => m.start.saturating_sub(self.config.preview_context_offset),
            PickerItem::Slot(meta) => meta.cursor_offset,
            _ => 0,
        };

        let key = (full_path.clone(), load_offset);
        if self.last_preview_key.as_ref() == Some(&key) {
            return;
        }

        self.preview_path = Some(full_path.clone());
        self.last_preview_key = Some(key);
        self.load_file_preview(&full_path, &base_path, load_offset, cols);
    }

    fn load_file_preview(
        &mut self,
        full_path: &Path,
        fallback_root: &Path,
        load_offset: u64,
        cols: usize,
    ) {
        let target_path = if self.enforce_workspace_boundary {
            let root = self.workspace_root.as_deref().unwrap_or(fallback_root);
            let Ok(canonical_root) = std::fs::canonicalize(root) else {
                self.preview_view = None;
                return;
            };
            let Ok(canonical_target) = std::fs::canonicalize(full_path) else {
                self.preview_view = None;
                return;
            };
            if !canonical_target.starts_with(&canonical_root) {
                self.preview_view = None;
                return;
            }
            canonical_target
        } else {
            full_path.to_path_buf()
        };

        match crate::os_io::open_regular_file_readonly(&target_path) {
            Ok(file) => {
                let buff_file = crate::buffered_file::BufferedFile::new(
                    file,
                    self.config.preview_buffer_capacity,
                );
                if let Ok(view) = BufferedFileView::new_at(buff_file, cols, load_offset) {
                    self.preview_view = Some(view);
                } else {
                    self.preview_view = None;
                }
            }
            Err(_) => {
                self.preview_view = None;
            }
        }
    }

    pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
        let popup_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage((crate::config::PERCENT_FULL - percent_y) / 2),
                Constraint::Percentage(percent_y),
                Constraint::Percentage((crate::config::PERCENT_FULL - percent_y) / 2),
            ])
            .split(r);

        let middle = popup_layout.get(1).copied().unwrap_or(r);

        let horiz_layout = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage((crate::config::PERCENT_FULL - percent_x) / 2),
                Constraint::Percentage(percent_x),
                Constraint::Percentage((crate::config::PERCENT_FULL - percent_x) / 2),
            ])
            .split(middle);

        horiz_layout.get(1).copied().unwrap_or(r)
    }

    pub fn render(&mut self, frame: &mut Frame, theme: &Theme, picker_config: &PickerConfig) {
        let popup_area = Self::centered_rect(crate::config::PICKER_RECT_WIDTH, crate::config::PICKER_RECT_HEIGHT, frame.area());
        frame.render_widget(Clear, popup_area);
        let is_preview_active = popup_area.width >= picker_config.min_preview_width;

        let left_split = crate::config::PICKER_PREVIEW_SPLIT;
        let right_split = crate::config::PERCENT_FULL.saturating_sub(left_split);

        let columns = if is_preview_active {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(left_split), Constraint::Percentage(right_split)])
                .split(popup_area)
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(crate::config::PERCENT_FULL)])
                .split(popup_area)
        };

        if let Some(&left_rect) = columns.first() {
            let items_layout = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(crate::config::PICKER_INPUT_HEIGHT), Constraint::Min(1)])
                .split(left_rect);

            if let Some(&input_rect) = items_layout.first() {
                self.render_search_input(frame, theme, input_rect);
            }
            if let Some(&results_rect) = items_layout.get(1) {
                self.render_matches_list(frame, theme, results_rect);
            }
        }

        if is_preview_active {
            if let Some(&right_rect) = columns.get(1) {
                self.render_preview_panel(frame, theme, right_rect);
            }
        }
    }

    fn render_search_input(&self, frame: &mut Frame, theme: &Theme, rect: Rect) {
        let search_title = match self.mode {
            PickerMode::FileSearch => "Search Files",
            PickerMode::GrepMatches => "Matches Query",
            PickerMode::ViewSwitcher => "Switch View Mode",
            PickerMode::SlotSwitcher => "Switch Open Slot",
        };
        let input_block = Block::bordered()
            .title(search_title)
            .border_style(theme.title);

        let input_text = if self.query.is_empty() {
            Line::from(vec![Span::styled("Type to search...", theme.empty)])
        } else {
            Line::from(vec![Span::raw(&self.query), Span::styled("█", theme.title)])
        };
        frame.render_widget(Paragraph::new(input_text).block(input_block), rect);
    }

    fn render_matches_list(&self, frame: &mut Frame, theme: &Theme, rect: Rect) {
        let results_title = match self.mode {
            PickerMode::FileSearch => format!("Results ({})", self.items.len()),
            PickerMode::GrepMatches => {
                let actual_matches = self
                    .items
                    .len()
                    .saturating_sub(if self.has_more_backward { 1 } else { 0 })
                    .saturating_sub(if self.has_more_forward { 1 } else { 0 });
                format!("Matches ({})", actual_matches)
            }
            PickerMode::ViewSwitcher => format!("Available Views ({})", self.items.len()),
            PickerMode::SlotSwitcher => format!("Open Slots ({})", self.items.len()),
        };
        let results_block = Block::bordered()
            .title(results_title)
            .border_style(theme.address);
        let results_inner = results_block.inner(rect);
        frame.render_widget(results_block, rect);

        let visible_rows = results_inner.height as usize;
        let start_idx = if self.cursor < visible_rows {
            0
        } else {
            self.cursor - visible_rows + 1
        };

        for i in 0..visible_rows {
            let idx = start_idx + i;
            if idx >= self.items.len() {
                break;
            }
            let line_rect = Rect::new(
                results_inner.x,
                results_inner.y + i as u16,
                results_inner.width,
                1,
            );
            self.render_match_row(frame, theme, &self.items[idx], idx == self.cursor, line_rect);
        }
    }

    fn render_match_row(
        &self,
        frame: &mut Frame,
        theme: &Theme,
        item: &PickerItem,
        is_selected: bool,
        line_rect: Rect,
    ) {
        let display_str = item.display_string();
        let is_item_sentinel = item.is_sentinel();

        let line = if is_selected {
            let text_style = if is_item_sentinel {
                theme.title.bold().reversed()
            } else {
                theme.title.reversed()
            };
            Line::from(vec![
                Span::styled("> ", theme.title.bold()),
                Span::styled(&display_str, text_style),
            ])
        } else {
            let text_style = if is_item_sentinel {
                theme.style_null.italic()
            } else {
                theme.style_other
            };
            Line::from(vec![
                Span::raw("  "),
                Span::styled(&display_str, text_style),
            ])
        };

        frame.render_widget(Paragraph::new(line), line_rect);
    }

    fn build_preview_constraints(&self, preview_cols: usize) -> Vec<Constraint> {
        crate::ui::compute_pane_constraints(self.preview_transformer.as_ref(), preview_cols)
    }

    fn render_preview_panel(&mut self, frame: &mut Frame, theme: &Theme, rect: Rect) {
        let title_path = self
            .items
            .get(self.cursor)
            .map(|item| item.display_string())
            .unwrap_or_default();
        let preview_block = Block::bordered()
            .title(format!("Preview [{}] ({})", self.preview_transformer.id(), title_path))
            .border_style(theme.title);

        let preview_inner = preview_block.inner(rect);
        frame.render_widget(preview_block, rect);

        let preview_cols = if preview_inner.width > 0 {
            self.preview_transformer
                .calculate_cols(preview_inner.width as usize)
                .max(1)
        } else {
            0
        };

        self.update_preview(preview_cols);

        if let Some(ref mut preview_view) = self.preview_view {
            let rows = preview_inner.height as usize;
            preview_view.resize(preview_cols, rows);

            let viewport_abs_start = preview_view.viewport_start_offset();
            let _ = ViewTransformer::transform(
                self.preview_transformer.as_mut(),
                preview_view.active_bytes(),
                preview_cols,
                viewport_abs_start,
                viewport_abs_start,
                &[],
                None,
            );
            let line_count = self.preview_transformer.line_count();

            let constraints = self.build_preview_constraints(preview_cols);
            let data_panes = Layout::default()
                .direction(Direction::Horizontal)
                .constraints(constraints)
                .split(preview_inner);

            self.draw_preview_rows(
                frame,
                theme,
                &data_panes,
                rows,
                line_count,
            );
        } else if let Some(selected_item) = self.items.get(self.cursor) {
            if selected_item.target_path(std::path::Path::new(".")).is_none() {
                selected_item.render_custom_preview(frame, theme, preview_inner);
            } else {
                self.render_preview_error_message(frame, rect);
            }
        } else {
            self.render_preview_error_message(frame, rect);
        }
    }

    fn render_preview_error_message(&self, frame: &mut Frame, rect: Rect) {
        let msg = if self.items.is_empty() {
            "No files matched"
        } else if self.preview_path.as_ref().is_some_and(|p| p.is_dir()) {
            "Directory selected"
        } else {
            "Permission Denied or Unreadable"
        };
        let mx = rect.x + (rect.width.saturating_sub(msg.len() as u16) / 2);
        let my = rect.y + (rect.height / 2);
        let buf = frame.buffer_mut();
        buf.set_string(
            mx,
            my,
            msg,
            Style::default().fg(ratatui::style::Color::Red).bold(),
        );
    }

    fn draw_preview_rows(
        &self,
        frame: &mut Frame,
        theme: &Theme,
        data_panes: &[Rect],
        rows: usize,
        line_count: usize,
    ) {
        let buf = frame.buffer_mut();
        let mut scratch = Vec::with_capacity(32);
        let panes = self.preview_transformer.panes();

        for (pane_idx, (_pane, pane_rect)) in panes.iter().zip(data_panes.iter()).enumerate() {
            for line_idx in 0..rows.min(line_count) {
                scratch.clear();
                self.preview_transformer.fill_pane_spans(pane_idx, line_idx, theme, &mut scratch);
                if !scratch.is_empty() {
                    let y = pane_rect.y + line_idx as u16;
                    crate::ui::render_pane_line(buf, y, pane_rect.x, pane_rect.width, &scratch);
                }
            }
        }
    }
}

impl PickerComponent {
    fn handle_type_char(&mut self, c: char, ctx: &mut AppContext) -> crate::Result<bool> {
        self.query.push(c);
        self.cursor = 0;
        self.update_search();
        self.update_preview(ctx.cols);
        ctx.emit(AppSignal::MarkDirty);
        Ok(true)
    }

    fn handle_backspace(&mut self, ctx: &mut AppContext) -> crate::Result<bool> {
        if !self.query.is_empty() {
            self.query.pop();
            self.cursor = 0;
            self.update_search();
            self.update_preview(ctx.cols);
            ctx.emit(AppSignal::MarkDirty);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn handle_cursor_move(&mut self, is_down: bool, ctx: &mut AppContext) -> crate::Result<bool> {
        if !self.items.is_empty() {
            let old_cursor = self.cursor;
            if is_down {
                self.cursor = (self.cursor + 1).min(self.items.len().saturating_sub(1));
            } else {
                self.cursor = self.cursor.saturating_sub(1);
            }
            if self.cursor != old_cursor {
                self.update_preview(ctx.cols);
            }
        }
        ctx.emit(AppSignal::MarkDirty);
        Ok(true)
    }

    fn handle_confirm_selection(&mut self, ctx: &mut AppContext) -> crate::Result<bool> {
        if self.items.is_empty() || self.cursor >= self.items.len() {
            ctx.emit(AppSignal::PopLayer);
            return Ok(true);
        }

        let item = &self.items[self.cursor];
        match item {
            PickerItem::File { relative_display, path } => {
                self.handle_file_item_confirm(relative_display, path, ctx);
            }
            PickerItem::GrepMatch(m) => {
                ctx.emit(AppSignal::LoadFileAtOffset(m.file_path.clone(), m.start));
                ctx.emit(AppSignal::PopLayer);
            }
            PickerItem::View { id, .. } => {
                ctx.emit(AppSignal::SelectView(id.clone()));
                ctx.emit(AppSignal::PopLayer);
            }
            PickerItem::Slot(meta) => {
                ctx.emit(AppSignal::FocusSlot(meta.id));
                ctx.emit(AppSignal::PopLayer);
            }
        }
        Ok(true)
    }

    fn handle_file_item_confirm(&self, relative_display: &str, path: &Path, ctx: &mut AppContext) {
        if relative_display.contains("Load Previous") {
            ctx.emit(AppSignal::LoadMoreGrepMatches(false));
            ctx.emit(AppSignal::PopLayer);
        } else if relative_display.contains("Load Next") {
            ctx.emit(AppSignal::LoadMoreGrepMatches(true));
            ctx.emit(AppSignal::PopLayer);
        } else {
            let mut base_path = PathBuf::from(".");
            if let Some(ref shared_picker) = self.file_picker
                && let Ok(picker_guard) = shared_picker.read()
                && let Some(ref p) = *picker_guard
            {
                base_path = p.base_path().to_path_buf();
            }
            let full_path = base_path.join(path);
            ctx.emit(AppSignal::LoadFile(full_path));
            ctx.emit(AppSignal::PopLayer);
        }
    }
}

impl Component for PickerComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        match action {
            AppAction::TypeChar(c) => self.handle_type_char(*c, ctx),
            AppAction::Backspace => self.handle_backspace(ctx),
            AppAction::MoveCursorUp => self.handle_cursor_move(false, ctx),
            AppAction::MoveCursorDown => self.handle_cursor_move(true, ctx),
            AppAction::ConfirmSelection => self.handle_confirm_selection(ctx),
            AppAction::DismissFinder => {
                ctx.emit(AppSignal::PopLayer);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transformer::HexSymbolTransformer;

    #[test]
    fn test_picker_item_helpers() {
        let base = Path::new("/workspace");
        let file_item = PickerItem::File {
            path: PathBuf::from("src/picker.rs"),
            relative_display: "src/picker.rs".to_string(),
        };

        assert_eq!(
            file_item.target_path(base),
            Some(PathBuf::from("/workspace/src/picker.rs"))
        );
        assert_eq!(file_item.display_string(), "src/picker.rs");
        assert_eq!(file_item.highlight_range(), None);
        assert!(!file_item.is_sentinel());

        let sentinel_item = PickerItem::File {
            path: PathBuf::new(),
            relative_display: "▲ Load Previous".to_string(),
        };
        assert!(sentinel_item.is_sentinel());
        assert_eq!(sentinel_item.display_string(), "▲ Load Previous");

        let grep_match = crate::search::GrepMatch {
            file_path: PathBuf::from("/workspace/foo.txt"),
            start: 100,
            end: 110,
            preview: "match".to_string(),
        };
        let grep_item = PickerItem::GrepMatch(grep_match);
        assert_eq!(
            grep_item.target_path(base),
            Some(PathBuf::from("/workspace/foo.txt"))
        );
        assert_eq!(grep_item.display_string(), "[0x00000064] match");
        assert_eq!(grep_item.highlight_range(), Some((100, 110)));
        assert!(!grep_item.is_sentinel());

        let view_item = PickerItem::View {
            id: "core.hex_symbol".to_string(),
            name: "Hex View".to_string(),
        };
        assert_eq!(view_item.target_path(base), None);
    }

    #[test]
    fn test_picker_grep_matches_init_and_navigation() {
        let matches = vec![
            crate::search::GrepMatch {
                file_path: PathBuf::from("/workspace/foo.txt"),
                start: 100,
                end: 110,
                preview: "match 1".to_string(),
            },
            crate::search::GrepMatch {
                file_path: PathBuf::from("/workspace/foo.txt"),
                start: 200,
                end: 210,
                preview: "match 2".to_string(),
            },
        ];

        // Init with previous and next sentinels
        let mut picker = PickerComponent::new_grep_matches(
            matches,
            "query".to_string(),
            true,
            true,
            Box::new(HexSymbolTransformer::default()),
            &PickerConfig::default(),
        );
        assert_eq!(picker.items.len(), 4);
        assert!(picker.items[0].is_sentinel());
        assert!(picker.items[3].is_sentinel());
        assert_eq!(picker.cursor, 1); // Focused on first real match

        // Navigate Down
        let mut signals = Vec::new();
        let mut input_mode = crate::config::InputMode::Normal;
        let mut ctx = AppContext {
            cols: 80,
            rows: 24,
            input_mode: &mut input_mode,
            signals: &mut signals,
        };

        picker
            .handle_action(&AppAction::MoveCursorDown, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 2);

        picker
            .handle_action(&AppAction::MoveCursorDown, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 3); // sentinel focused

        // Clamp Down
        picker
            .handle_action(&AppAction::MoveCursorDown, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 3);

        // Navigate Up
        picker
            .handle_action(&AppAction::MoveCursorUp, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 2);

        picker
            .handle_action(&AppAction::MoveCursorUp, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 1);

        picker
            .handle_action(&AppAction::MoveCursorUp, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 0); // sentinel focused

        // Clamp Up
        picker
            .handle_action(&AppAction::MoveCursorUp, &mut ctx)
            .unwrap();
        assert_eq!(picker.cursor, 0);
    }

    #[test]
    fn test_picker_selection_signals() {
        let matches = vec![crate::search::GrepMatch {
            file_path: PathBuf::from("/workspace/foo.txt"),
            start: 100,
            end: 110,
            preview: "match 1".to_string(),
        }];

        let mut picker = PickerComponent::new_grep_matches(
            matches,
            "query".to_string(),
            true,
            true,
            Box::new(HexSymbolTransformer::default()),
            &PickerConfig::default(),
        );
        let mut signals = Vec::new();

        // Select ▲ Load Previous sentinel at index 0
        picker.cursor = 0;
        {
            let mut input_mode = crate::config::InputMode::Normal;
            let mut ctx = AppContext {
                cols: 80,
                rows: 24,
                input_mode: &mut input_mode,
                signals: &mut signals,
            };
            picker
                .handle_action(&AppAction::ConfirmSelection, &mut ctx)
                .unwrap();
        }
        assert!(
            signals
                .iter()
                .any(|s| matches!(s, AppSignal::LoadMoreGrepMatches(false)))
        );
        assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
        signals.clear();

        // Select ▼ Load Next sentinel at index 2
        picker.cursor = 2;
        {
            let mut input_mode = crate::config::InputMode::Normal;
            let mut ctx = AppContext {
                cols: 80,
                rows: 24,
                input_mode: &mut input_mode,
                signals: &mut signals,
            };
            picker
                .handle_action(&AppAction::ConfirmSelection, &mut ctx)
                .unwrap();
        }
        assert!(
            signals
                .iter()
                .any(|s| matches!(s, AppSignal::LoadMoreGrepMatches(true)))
        );
        assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
        signals.clear();

        // Select GrepMatch at index 1
        picker.cursor = 1;
        {
            let mut input_mode = crate::config::InputMode::Normal;
            let mut ctx = AppContext {
                cols: 80,
                rows: 24,
                input_mode: &mut input_mode,
                signals: &mut signals,
            };
            picker
                .handle_action(&AppAction::ConfirmSelection, &mut ctx)
                .unwrap();
        }
        assert!(
            signals
                .iter()
                .any(|s| matches!(s, AppSignal::LoadFileAtOffset(_, 100)))
        );
        assert!(signals.iter().any(|s| matches!(s, AppSignal::PopLayer)));
    }

    #[test]
    fn test_picker_preview_polymorphic_column_calculation_and_rendering() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        use std::io::Write;

        let path = std::env::temp_dir().join("test_picker_preview.txt");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"Hexing Unit Picker Preview Content Test").unwrap();
        }

        let matches = vec![crate::search::GrepMatch {
            file_path: path.clone(),
            start: 0,
            end: 10,
            preview: "Hexing Unit".to_string(),
        }];

        let mut picker = PickerComponent::new_grep_matches(
            matches,
            "Hexing".to_string(),
            false,
            false,
            Box::new(HexSymbolTransformer::default()),
            &PickerConfig::default(),
        );

        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut frame = terminal.get_frame();

        picker.render(&mut frame, &Theme::default(), &PickerConfig::default());

        let preview_cols = picker.preview_transformer.calculate_cols(40);
        assert!(preview_cols >= 1);

        let _ = std::fs::remove_file(&path);
    }
}
