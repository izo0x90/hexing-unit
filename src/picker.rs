use crate::buffered_file::{BufferedFileView, classify_byte, special_chars, HexSymbolTransformer, ViewTransformer};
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
}

impl PickerItem {
    /// Returns the absolute filesystem path of the hovered item.
    pub fn target_path(&self, base_dir: &Path) -> PathBuf {
        match self {
            PickerItem::File { path, .. } => base_dir.join(path),
            PickerItem::GrepMatch(m) => m.file_path.clone(),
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
        }
    }

    /// Returns the exact byte boundaries to highlight inside the live preview pane.
    pub fn highlight_range(&self) -> Option<(u64, u64)> {
        match self {
            PickerItem::File { .. } => None,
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
}

pub struct PickerComponent {
    pub query: String,
    pub cursor: usize,
    pub items: Vec<PickerItem>,
    pub mode: PickerMode,
    pub active: bool,
    pub preview_mode: PreviewMode,
    pub preview_path: Option<PathBuf>,
    pub preview_view: Option<BufferedFileView>,
    pub preview_transformer: HexSymbolTransformer,
    pub file_picker: Option<SharedFilePicker>,
    pub has_more_backward: bool,
    pub has_more_forward: bool,
    pub config: PickerConfig,
}

impl PickerComponent {
    pub fn new_file_search(shared_picker: SharedFilePicker, config: &PickerConfig) -> Self {
        let mut s = Self {
            query: String::new(),
            cursor: 0,
            items: Vec::new(),
            mode: PickerMode::FileSearch,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            preview_view: None,
            preview_transformer: HexSymbolTransformer::new(),
            file_picker: Some(shared_picker),
            has_more_backward: false,
            has_more_forward: false,
            config: config.clone(),
        };
        s.update_search();
        s
    }

    pub fn new_grep_matches(
        matches: Vec<crate::search::GrepMatch>,
        query: String,
        has_more_backward: bool,
        has_more_forward: bool,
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
            items,
            mode: PickerMode::GrepMatches,
            active: true,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            preview_view: None,
            preview_transformer: HexSymbolTransformer::new(),
            file_picker: None,
            has_more_backward,
            has_more_forward,
            config: config.clone(),
        }
    }

    pub fn update_search(&mut self) {
        if self.mode != PickerMode::FileSearch {
            return;
        }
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
                        limit: 100,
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
    }

    pub fn update_preview(&mut self, cols: usize) {
        let selected_item = match self.items.get(self.cursor) {
            Some(item) => item,
            None => {
                self.preview_view = None;
                self.preview_path = None;
                return;
            }
        };

        if selected_item.is_sentinel() {
            self.preview_view = None;
            self.preview_path = None;
            return;
        }

        let mut base_path = PathBuf::from(".");
        if let Some(ref shared_picker) = self.file_picker
            && let Ok(picker_guard) = shared_picker.read()
            && let Some(ref p) = *picker_guard
        {
            base_path = p.base_path().to_path_buf();
        }
        let full_path = selected_item.target_path(&base_path);

        if full_path.is_dir() {
            self.preview_view = None;
            self.preview_path = Some(full_path);
            return;
        }

        let load_offset = match selected_item {
            PickerItem::GrepMatch(m) => m.start.saturating_sub(self.config.preview_context_offset),
            _ => 0,
        };

        let is_same_file = Some(&full_path) == self.preview_path.as_ref();
        let is_same_offset = match &self.preview_view {
            Some(view) => view.buffer_offset() == load_offset,
            None => false,
        };

        if is_same_file && is_same_offset {
            return;
        }

        self.preview_path = Some(full_path.clone());

        // Instantly open the file safely (with error checking to prevent permission crashes)
        match std::fs::OpenOptions::new().read(true).open(&full_path) {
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
                self.preview_view = None; // Permission Denied
            }
        }
    }

    pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
        let popup_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage((100 - percent_y) / 2),
                Constraint::Percentage(percent_y),
                Constraint::Percentage((100 - percent_y) / 2),
            ])
            .split(r);

        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage((100 - percent_x) / 2),
                Constraint::Percentage(percent_x),
                Constraint::Percentage((100 - percent_x) / 2),
            ])
            .split(popup_layout[1])[1]
    }

    pub fn render(&mut self, frame: &mut Frame, theme: &Theme, picker_config: &PickerConfig) {
        let popup_area = Self::centered_rect(85, 80, frame.area());
        frame.render_widget(Clear, popup_area);
        let is_preview_active = popup_area.width >= picker_config.min_preview_width;

        let columns = if is_preview_active {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
                .split(popup_area)
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(100)])
                .split(popup_area)
        };

        // Left Column (Search Panel)
        let items_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(1)])
            .split(columns[0]);

        // Search input
        let search_title = match self.mode {
            PickerMode::FileSearch => "Search Files",
            PickerMode::GrepMatches => "Matches Query",
        };
        let input_block = Block::bordered()
            .title(search_title)
            .border_style(theme.title);

        let input_text = if self.query.is_empty() {
            Line::from(vec![Span::styled("Type to search...", theme.empty)])
        } else {
            Line::from(vec![Span::raw(&self.query), Span::styled("█", theme.title)])
        };
        frame.render_widget(
            Paragraph::new(input_text).block(input_block),
            items_layout[0],
        );

        // Matches list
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
        };
        let results_block = Block::bordered()
            .title(results_title)
            .border_style(theme.address);
        let results_inner = results_block.inner(items_layout[1]);
        frame.render_widget(results_block, items_layout[1]);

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
            let item = &self.items[idx];
            let is_selected = idx == self.cursor;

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

            let line_rect = Rect::new(
                results_inner.x,
                results_inner.y + i as u16,
                results_inner.width,
                1,
            );
            frame.render_widget(Paragraph::new(line), line_rect);
        }

        // Right Column (Hex Preview)
        if is_preview_active && columns.len() > 1 {
            let title_path = self
                .items
                .get(self.cursor)
                .map(|item| item.display_string())
                .unwrap_or_default();
            let preview_block = Block::bordered()
                .title(format!("Hex Preview ({})", title_path))
                .border_style(theme.title);

            let preview_inner = preview_block.inner(columns[1]);
            frame.render_widget(preview_block, columns[1]);

            // Make sure the preview is updated before rendering
            self.update_preview(16); // Trigger preview loading

            if let Some(ref mut preview_view) = self.preview_view {
                let cols = ((preview_inner
                    .width
                    .saturating_sub(crate::ui::layout_consts::ADDRESS_PREFIX_PADDING)
                    / crate::ui::layout_consts::FINDER_PREVIEW_COLUMN_DIVISOR as u16)
                    as usize)
                    .min(16)
                    .max(4);
                let rows = preview_inner.height as usize;

                preview_view.resize(cols, rows);

                let viewport_abs_start = preview_view.buffer_offset() + preview_view.start as u64;
                self.preview_transformer.transform(preview_view.active_bytes(), cols, viewport_abs_start as usize);
                let line_count = self.preview_transformer.line_count();
                let buf = frame.buffer_mut();

                let highlight_range = self
                    .items
                    .get(self.cursor)
                    .and_then(|item| item.highlight_range());

                for r in 0..rows {
                    if r >= line_count {
                        break;
                    }
                    let y = preview_inner.y + r as u16;
                    let start = viewport_abs_start + (r * cols) as u64;

                    // 1. Draw Address
                    let addr_str = format!("{:08x}", start);
                    buf.set_string(preview_inner.x, y, &addr_str, theme.address);

                    // Separator 1
                    let sep_x_1 = preview_inner.x + 8;
                    if sep_x_1 < preview_inner.x + preview_inner.width {
                        buf.set_string(sep_x_1, y, " │", theme.separator);
                    }

                    // 2. Draw Hex bytes
                    let hex_line = self.preview_transformer.get_pane_line(1, r).unwrap_or("");
                    let hex_start_x = preview_inner.x + 11;
                    for byte_idx in 0..cols {
                        if byte_idx * 2 + 2 <= hex_line.len() {
                            let byte_digits = &hex_line[byte_idx * 2..byte_idx * 2 + 2];
                            if let Ok(byte_val) =
                                u8::from_str_radix(byte_digits, crate::config::HEX_RADIX)
                            {
                                let category = classify_byte(byte_val);
                                let mut style = theme.get_style(category);

                                let byte_file_offset =
                                    viewport_abs_start + (r * cols) as u64 + byte_idx as u64;
                                let is_highlighted = if let Some((hs, he)) = highlight_range {
                                    byte_file_offset >= hs && byte_file_offset < he
                                } else {
                                    false
                                };

                                if is_highlighted {
                                    style = theme.search;
                                }

                                let bx = hex_start_x + (byte_idx as u16 * crate::ui::layout_consts::FINDER_PREVIEW_SEPARATOR_STRIDE);
                                if bx + 2 <= preview_inner.x + preview_inner.width {
                                    buf.set_string(bx, y, byte_digits, style);
                                }
                            }
                        }
                    }

                    // Separator 2
                    let sep_x_2 = hex_start_x
                        + (cols as u16 * crate::ui::layout_consts::FINDER_PREVIEW_SEPARATOR_STRIDE);
                    if sep_x_2 < preview_inner.x + preview_inner.width {
                        buf.set_string(sep_x_2, y, "│ ", theme.separator);
                    }

                    // 3. Draw ASCII characters
                    let str_line = self.preview_transformer.get_pane_line(2, r).unwrap_or("");
                    let ascii_start_x = sep_x_2 + 2;
                    let mut char_idx = 0;
                    for ch in str_line.chars() {
                        let ax = ascii_start_x + char_idx;
                        if ax >= preview_inner.x + preview_inner.width {
                            break;
                        }

                        let byte_file_offset =
                            viewport_abs_start + (r * cols) as u64 + char_idx as u64;
                        let is_highlighted = if let Some((hs, he)) = highlight_range {
                            byte_file_offset >= hs && byte_file_offset < he
                        } else {
                            false
                        };

                        let mut b = [0; 4];
                        let ch_str: &str = ch.encode_utf8(&mut b);

                        let mut style = if ch_str == special_chars::CONTINUATION {
                            theme.style_continuation
                        } else if ch_str == special_chars::NULL {
                            theme.style_null
                        } else if ch_str == special_chars::OTHER {
                            theme.style_other
                        } else if ch_str == special_chars::NEWLINE
                            || ch_str == special_chars::CR
                            || ch_str == special_chars::TAB
                            || ch_str == special_chars::SPACE
                            || ch_str == special_chars::DEL
                            || special_chars::CONTROL_PICTURES.contains(&ch_str)
                        {
                            theme.style_control
                        } else if ch.is_ascii_digit() {
                            theme.style_digit
                        } else if ch.is_ascii_graphic() {
                            theme.style_printable
                        } else {
                            theme.style_printable
                        };

                        if is_highlighted {
                            style = theme.search;
                        }

                        buf.set_string(ax, y, ch_str, style);
                        char_idx += 1;
                    }
                }
            } else {
                let msg = if self.items.is_empty() {
                    "No files matched"
                } else if self.preview_path.as_ref().is_some_and(|p| p.is_dir()) {
                    "Directory selected"
                } else {
                    "Permission Denied or Unreadable"
                };
                let mx = columns[1].x + (columns[1].width.saturating_sub(msg.len() as u16) / 2);
                let my = columns[1].y + (columns[1].height / 2);
                let buf = frame.buffer_mut();
                buf.set_string(
                    mx,
                    my,
                    msg,
                    Style::default().fg(ratatui::style::Color::Red).bold(),
                );
            }
        }
    }
}

impl Component for PickerComponent {
    fn handle_action(&mut self, action: &AppAction, ctx: &mut AppContext) -> crate::Result<bool> {
        match action {
            AppAction::TypeChar(c) => {
                if self.mode == PickerMode::FileSearch {
                    self.query.push(*c);
                    self.cursor = 0;
                    self.update_search();
                    self.update_preview(ctx.cols);
                    ctx.emit(AppSignal::MarkDirty);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            AppAction::Backspace => {
                if self.mode == PickerMode::FileSearch {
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
            AppAction::MoveCursorUp => {
                if !self.items.is_empty() {
                    let old_cursor = self.cursor;
                    self.cursor = self.cursor.saturating_sub(1);
                    if self.cursor != old_cursor {
                        self.update_preview(ctx.cols);
                    }
                }
                ctx.emit(AppSignal::MarkDirty);
                Ok(true)
            }
            AppAction::MoveCursorDown => {
                if !self.items.is_empty() {
                    let old_cursor = self.cursor;
                    self.cursor = (self.cursor + 1).min(self.items.len().saturating_sub(1));
                    if self.cursor != old_cursor {
                        self.update_preview(ctx.cols);
                    }
                }
                ctx.emit(AppSignal::MarkDirty);
                Ok(true)
            }
            AppAction::ConfirmSelection => {
                if !self.items.is_empty() && self.cursor < self.items.len() {
                    let item = &self.items[self.cursor];
                    match item {
                        PickerItem::File {
                            relative_display,
                            path,
                        } => {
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
                        PickerItem::GrepMatch(m) => {
                            ctx.emit(AppSignal::LoadFileAtOffset(m.file_path.clone(), m.start));
                            ctx.emit(AppSignal::PopLayer);
                        }
                    }
                } else {
                    ctx.emit(AppSignal::PopLayer);
                }
                Ok(true)
            }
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

    #[test]
    fn test_picker_item_helpers() {
        let base = Path::new("/workspace");
        let file_item = PickerItem::File {
            path: PathBuf::from("src/picker.rs"),
            relative_display: "src/picker.rs".to_string(),
        };

        assert_eq!(
            file_item.target_path(base),
            PathBuf::from("/workspace/src/picker.rs")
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
            PathBuf::from("/workspace/foo.txt")
        );
        assert_eq!(grep_item.display_string(), "[0x00000064] match");
        assert_eq!(grep_item.highlight_range(), Some((100, 110)));
        assert!(!grep_item.is_sentinel());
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
            file_size: 0,
            viewport_start_offset: 0,
            viewport_bytes_len: 0,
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
                file_size: 0,
                viewport_start_offset: 0,
                viewport_bytes_len: 0,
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
                file_size: 0,
                viewport_start_offset: 0,
                viewport_bytes_len: 0,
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
                file_size: 0,
                viewport_start_offset: 0,
                viewport_bytes_len: 0,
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
}
