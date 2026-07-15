use crate::buffered_file::{BufferedFileView, classify_byte, special_chars};
use crate::config::{PickerConfig, Theme};
use crossterm::event::KeyEvent;
use fff_search::{SharedFilePicker, SharedFrecency};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Clear, Paragraph};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewMode {
    Hex,
    PlainText,
    #[default]
    AutoDetect,
}

pub struct FuzzyFinderComponent {
    pub query: String,
    pub cursor: usize,
    pub results: Vec<String>,
    pub active: bool,
    pub preview_mode: PreviewMode,
    pub preview_path: Option<PathBuf>,
    pub preview_view: Option<BufferedFileView>,
    pub file_picker: Option<SharedFilePicker>,
    pub selected_file: Option<PathBuf>,
}

impl FuzzyFinderComponent {
    pub fn new(root: PathBuf, _picker_config: &PickerConfig) -> Self {
        let opts = fff_search::FilePickerOptions {
            base_path: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let shared_picker = SharedFilePicker::default();
        let shared_frecency = SharedFrecency::default();
        fff_search::FilePicker::new_with_shared_state(shared_picker.clone(), shared_frecency, opts)
            .unwrap();

        let mut s = Self {
            query: String::new(),
            cursor: 0,
            results: Vec::new(),
            active: false,
            preview_mode: PreviewMode::default(),
            preview_path: None,
            preview_view: None,
            file_picker: Some(shared_picker),
            selected_file: None,
        };
        s.update_search();
        s
    }

    pub fn update_search(&mut self) {
        if let Some(ref shared_picker) = self.file_picker {
            if let Ok(picker_guard) = shared_picker.read() {
                if let Some(ref p) = *picker_guard {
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
                    self.results = search_results
                        .items
                        .iter()
                        .map(|item| item.relative_path(p))
                        .collect();
                    self.cursor = if self.results.is_empty() {
                        0
                    } else {
                        self.cursor.min(self.results.len() - 1)
                    };
                }
            }
        }
    }

    pub fn update_preview(&mut self, cols: usize) {
        let selected_path_str = match self.results.get(self.cursor) {
            Some(p) => p,
            None => {
                self.preview_view = None;
                self.preview_path = None;
                return;
            }
        };

        let mut base_path = PathBuf::from(".");
        if let Some(ref shared_picker) = self.file_picker {
            if let Ok(picker_guard) = shared_picker.read() {
                if let Some(ref p) = *picker_guard {
                    base_path = p.base_path().to_path_buf();
                }
            }
        }
        let full_path = base_path.join(selected_path_str);

        if full_path.is_dir() {
            self.preview_view = None;
            self.preview_path = Some(full_path);
            return;
        }

        // Avoid reloading if we are already hovering over the same file
        if Some(&full_path) == self.preview_path.as_ref() {
            return;
        }

        self.preview_path = Some(full_path.clone());

        // Instantly open the file safely (with error checking to prevent permission crashes)
        match std::fs::OpenOptions::new().read(true).open(&full_path) {
            Ok(file) => {
                let buff_file = crate::buffered_file::BufferedFile::new(file, 1024); // Capped at 1KB
                if let Ok(view) = BufferedFileView::new(buff_file, cols) {
                    self.preview_view = Some(view);
                } else {
                    self.preview_view = None;
                }
            }
            Err(_) => {
                self.preview_view = None; // Renders elegant "Permission Denied" in UI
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
        let input_block = Block::bordered()
            .title("Search Files")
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
        let results_block = Block::bordered()
            .title(format!("Results ({})", self.results.len()))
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
            if idx >= self.results.len() {
                break;
            }
            let path = &self.results[idx];
            let is_selected = idx == self.cursor;

            let line = if is_selected {
                Line::from(vec![
                    Span::styled("> ", theme.title.bold()),
                    Span::styled(path, theme.title.reversed()),
                ])
            } else {
                Line::from(vec![Span::raw("  "), Span::styled(path, theme.style_other)])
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
            let title_path = self.results.get(self.cursor).cloned().unwrap_or_default();
            let preview_block = Block::bordered()
                .title(format!("Hex Preview ({})", title_path))
                .border_style(theme.title);

            let preview_inner = preview_block.inner(columns[1]);
            frame.render_widget(preview_block, columns[1]);

            // Make sure the preview is updated before rendering
            self.update_preview(16); // Trigger preview loading

            if let Some(ref mut preview_view) = self.preview_view {
                let cols = ((preview_inner.width.saturating_sub(13) / 4) as usize)
                    .min(16)
                    .max(4);
                let rows = preview_inner.height as usize;

                preview_view.resize(cols, rows);

                let viewport_abs_start = preview_view.buffer_offset() + preview_view.start as u64;
                let (str_lines, hex_lines) = preview_view.split_to_lines(cols);
                let buf = frame.buffer_mut();

                for r in 0..rows {
                    if r >= str_lines.len() || r >= hex_lines.len() {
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
                    let hex_line = hex_lines[r];
                    let hex_start_x = preview_inner.x + 11;
                    for byte_idx in 0..cols {
                        if byte_idx * 2 + 2 <= hex_line.len() {
                            let byte_digits = &hex_line[byte_idx * 2..byte_idx * 2 + 2];
                            if let Ok(byte_val) = u8::from_str_radix(byte_digits, 16) {
                                let category = classify_byte(byte_val);
                                let style = theme.get_style(category);
                                let bx = hex_start_x + (byte_idx as u16 * 3);
                                if bx + 2 <= preview_inner.x + preview_inner.width {
                                    buf.set_string(bx, y, byte_digits, style);
                                }
                            }
                        }
                    }

                    // Separator 2
                    let sep_x_2 = hex_start_x + (cols as u16 * 3);
                    if sep_x_2 < preview_inner.x + preview_inner.width {
                        buf.set_string(sep_x_2, y, "│ ", theme.separator);
                    }

                    // 3. Draw ASCII characters
                    let str_line = str_lines[r];
                    let ascii_start_x = sep_x_2 + 2;
                    let mut char_idx = 0;
                    for ch in str_line.chars() {
                        let ax = ascii_start_x + char_idx;
                        if ax >= preview_inner.x + preview_inner.width {
                            break;
                        }

                        let mut b = [0; 4];
                        let ch_str: &str = ch.encode_utf8(&mut b);

                        let style = if ch_str == special_chars::CONTINUATION {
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

                        buf.set_string(ax, y, ch_str, style);
                        char_idx += 1;
                    }
                }
            } else {
                let msg = if self.results.is_empty() {
                    "No files matched"
                } else if self.preview_path.as_ref().map_or(false, |p| p.is_dir()) {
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

impl crate::ui::Component for FuzzyFinderComponent {
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        file_view: Option<&mut BufferedFileView>,
        bindings: &crate::config::KeyBindings,
        ctx: &mut crate::ui::AppContext,
    ) -> crate::Result<bool> {
        let seq = vec![(key_event.code, key_event.modifiers)];
        match bindings.resolve_sequence(*ctx.input_mode, &seq) {
            crate::config::SequenceResult::Complete(action) => {
                self.handle_action(&action, file_view, ctx)
            }
            _ => Ok(false),
        }
    }

    fn handle_action(
        &mut self,
        action: &crate::config::AppAction,
        file_view: Option<&mut BufferedFileView>,
        ctx: &mut crate::ui::AppContext,
    ) -> crate::Result<bool> {
        match action {
            crate::config::AppAction::TypeChar(c) => {
                self.query.push(*c);
                self.cursor = 0;
                self.update_search();
                self.update_preview(ctx.cols);
                *ctx.is_dirty = true;
                Ok(true)
            }
            crate::config::AppAction::Backspace => {
                self.query.pop();
                self.cursor = 0;
                self.update_search();
                self.update_preview(ctx.cols);
                *ctx.is_dirty = true;
                Ok(true)
            }
            crate::config::AppAction::MoveCursorUp => {
                if !self.results.is_empty() {
                    let old_cursor = self.cursor;
                    self.cursor = self
                        .cursor
                        .saturating_sub(1)
                        .min(self.results.len().saturating_sub(1));
                    if self.cursor != old_cursor {
                        self.update_preview(ctx.cols);
                    }
                }
                *ctx.is_dirty = true;
                Ok(true)
            }
            crate::config::AppAction::MoveCursorDown => {
                if !self.results.is_empty() {
                    let old_cursor = self.cursor;
                    self.cursor = (self.cursor + 1).min(self.results.len().saturating_sub(1));
                    if self.cursor != old_cursor {
                        self.update_preview(ctx.cols);
                    }
                }
                *ctx.is_dirty = true;
                Ok(true)
            }
            crate::config::AppAction::ConfirmSelection => {
                if !self.results.is_empty() && self.cursor < self.results.len() {
                    let path = &self.results[self.cursor];
                    self.selected_file = Some(PathBuf::from(path));
                    self.active = false;
                }
                *ctx.active_view = if file_view.is_some() {
                    crate::config::ViewMode::Hex
                } else {
                    crate::config::ViewMode::Welcome
                };
                *ctx.is_dirty = true;
                Ok(true)
            }
            crate::config::AppAction::DismissFinder => {
                self.active = false;
                *ctx.active_view = if file_view.is_some() {
                    crate::config::ViewMode::Hex
                } else {
                    crate::config::ViewMode::Welcome
                };
                *ctx.is_dirty = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

use ratatui::text::{Line, Span};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PickerConfig;

    #[test]
    fn test_fuzzy_finder_init() {
        let root = std::env::temp_dir();
        let config = PickerConfig::default();
        let finder = FuzzyFinderComponent::new(root, &config);

        assert_eq!(finder.query, "");
        assert_eq!(finder.cursor, 0);
        assert_eq!(finder.active, false);
        assert_eq!(finder.preview_mode, PreviewMode::AutoDetect);
        assert_eq!(finder.preview_path, None);
        assert_eq!(finder.selected_file, None);
    }

    #[test]
    fn test_centered_rect() {
        let area = Rect::new(0, 0, 100, 100);
        let rect = FuzzyFinderComponent::centered_rect(80, 80, area);
        assert_eq!(rect.width, 80);
        assert_eq!(rect.height, 80);
        assert_eq!(rect.x, 10);
        assert_eq!(rect.y, 10);
    }

    #[test]
    fn test_fuzzy_finder_key_handling() {
        use crate::config::{KeyBindings, ViewMode};
        use crate::ui::AppContext;
        use crate::ui::Component;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let root = std::env::temp_dir();
        let config = PickerConfig::default();
        let mut finder = FuzzyFinderComponent::new(root, &config);
        finder.active = true;
        finder.results = vec![
            "file1.txt".to_string(),
            "file2.txt".to_string(),
            "file3.txt".to_string(),
        ];

        let bindings = KeyBindings::default();
        let mut exit = false;
        let mut is_dirty = false;
        let mut active_view = ViewMode::FuzzyFinder;
        let mut input_mode = crate::config::InputMode::Insert;
        let mut ctx = AppContext {
            exit: &mut exit,
            is_dirty: &mut is_dirty,
            active_view: &mut active_view,
            input_mode: &mut input_mode,
            cols: 80,
            rows: 24,
        };

        // Test printable character entry
        let key_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_a, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.query, "a");
        assert_eq!(finder.cursor, 0); // Reset cursor on query change

        // Test backspace
        let key_back = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_back, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.query, "");

        // Reset results as they might be updated by update_search which runs against temp directory
        finder.results = vec![
            "file1.txt".to_string(),
            "file2.txt".to_string(),
            "file3.txt".to_string(),
        ];
        finder.cursor = 0;

        // Test navigation Down
        let key_down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_down, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.cursor, 1);

        // Test navigation Ctrl-N
        let key_ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        let handled = finder
            .handle_key_event(key_ctrl_n, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.cursor, 2);

        // Test navigation Up
        let key_up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_up, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.cursor, 1);

        // Test navigation Ctrl-P
        let key_ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        let handled = finder
            .handle_key_event(key_ctrl_p, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.cursor, 0);

        // Test boundary clamping (Up when cursor is 0)
        let handled = finder
            .handle_key_event(key_up, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.cursor, 0);

        // Test boundary clamping (Down beyond list end)
        let key_down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        finder
            .handle_key_event(key_down, None, &bindings, &mut ctx)
            .unwrap(); // to 1
        finder
            .handle_key_event(key_down, None, &bindings, &mut ctx)
            .unwrap(); // to 2
        let handled = finder
            .handle_key_event(key_down, None, &bindings, &mut ctx)
            .unwrap(); // clamped to 2
        assert!(handled);
        assert_eq!(finder.cursor, 2);

        // Test ESC/Dismiss key routing state changes
        let key_esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_esc, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.active, false);
        assert_eq!(*ctx.active_view, ViewMode::Welcome); // Since file_view is None

        // Test Enter/Confirm key routing state changes
        finder.active = true;
        finder.cursor = 1;
        let key_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let handled = finder
            .handle_key_event(key_enter, None, &bindings, &mut ctx)
            .unwrap();
        assert!(handled);
        assert_eq!(finder.selected_file, Some(PathBuf::from("file2.txt")));
        assert_eq!(finder.active, false);
        assert_eq!(*ctx.active_view, ViewMode::Welcome);
    }
}
