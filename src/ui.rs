use std::io::Result;

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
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

use crate::config::{AppAction, KeyBindings, Theme, ViewMode};

pub struct AppContext<'a> {
    pub exit: &'a mut bool,
    pub is_dirty: &'a mut bool,
    pub active_view: &'a mut ViewMode,
    pub cols: usize,
    pub rows: usize,
}

pub trait Component {
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        file_view: Option<&mut BufferedFileView>,
        bindings: &KeyBindings,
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
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        file_view: Option<&mut BufferedFileView>,
        bindings: &KeyBindings,
        ctx: &mut AppContext,
    ) -> crate::Result<bool> {
        let file_view = match file_view {
            Some(fv) => fv,
            None => return Ok(false),
        };
        let code = key_event.code;
        let mods = key_event.modifiers;
        let file_size_val = file_view.file_size().unwrap_or(0);

        if let Some(action) = bindings.mappings.get(&(code, mods)) {
            match action {
                AppAction::Quit => {
                    return Ok(false); // Bubbles up to top level
                }
                AppAction::MoveCursorLeft => {
                    if self.cursor_offset > 0 {
                        self.cursor_offset -= 1;
                        self.ensure_cursor_visible(file_view, ctx.cols)?;
                        *ctx.is_dirty = true;
                    }
                }
                AppAction::MoveCursorRight => {
                    if self.cursor_offset < file_size_val.saturating_sub(1) {
                        self.cursor_offset += 1;
                        self.ensure_cursor_visible(file_view, ctx.cols)?;
                        *ctx.is_dirty = true;
                    }
                }
                AppAction::MoveCursorUp => {
                    if self.cursor_offset >= ctx.cols as u64 {
                        self.cursor_offset -= ctx.cols as u64;
                        self.ensure_cursor_visible(file_view, ctx.cols)?;
                        *ctx.is_dirty = true;
                    }
                }
                AppAction::MoveCursorDown => {
                    if self.cursor_offset + (ctx.cols as u64) < file_size_val {
                        self.cursor_offset += ctx.cols as u64;
                        self.ensure_cursor_visible(file_view, ctx.cols)?;
                        *ctx.is_dirty = true;
                    }
                }
                AppAction::ScrollDownPage => {
                    let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                    file_view.slide_view(page_size_bytes)?;
                    self.cursor_offset = self
                        .cursor_offset
                        .saturating_add(page_size_bytes as u64)
                        .min(file_size_val.saturating_sub(1));
                    *ctx.is_dirty = true;
                }
                AppAction::ScrollUpPage => {
                    let page_size_bytes = (ctx.rows * ctx.cols) as i64;
                    file_view.slide_view(-page_size_bytes)?;
                    self.cursor_offset = self.cursor_offset.saturating_sub(page_size_bytes as u64);
                    *ctx.is_dirty = true;
                }
                AppAction::ScrollToTop => {
                    let current_offset = file_view.buffer_offset() + file_view.start as u64;
                    file_view.slide_view(-(current_offset as i64))?;
                    self.cursor_offset = 0;
                    *ctx.is_dirty = true;
                }
                AppAction::ScrollToBottom => {
                    let page_size = (ctx.rows * ctx.cols) as u64;
                    let target_view_start = file_size_val.saturating_sub(page_size);
                    let current_offset = file_view.buffer_offset() + file_view.start as u64;
                    file_view.slide_view(target_view_start as i64 - current_offset as i64)?;
                    self.cursor_offset = file_size_val.saturating_sub(1);
                    *ctx.is_dirty = true;
                }
                AppAction::ToggleViewMode => {
                    *ctx.active_view = match *ctx.active_view {
                        ViewMode::Hex => ViewMode::PlainText,
                        ViewMode::PlainText => ViewMode::Hex,
                        ViewMode::Welcome => ViewMode::Welcome,
                    };
                    *ctx.is_dirty = true;
                }
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlainTextViewComponent;

impl Component for PlainTextViewComponent {
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
        _file_view: Option<&mut BufferedFileView>,
        bindings: &KeyBindings,
        _ctx: &mut AppContext,
    ) -> crate::Result<bool> {
        let code = key_event.code;
        let mods = key_event.modifiers;

        if let Some(action) = bindings.mappings.get(&(code, mods)) {
            match action {
                AppAction::Quit => {
                    return Ok(false); // Bubbles up
                }
                _ => Ok(false),
            }
        } else {
            Ok(false)
        }
    }
}

pub struct UIApp {
    exit: bool,
    file_view: Option<BufferedFileView>,
    file_path: Option<std::path::PathBuf>,
    theme: Theme,
    pub bindings: KeyBindings,

    pub active_view: ViewMode,
    pub welcome_component: WelcomeComponent,
    pub hex_component: HexViewComponent,
    pub plain_text_component: PlainTextViewComponent,

    // Caching/State Retention
    is_dirty: bool,                        // True if scroll or resize occurred
    last_area: Option<Rect>,               // Tracks screen area changes
    cached_layout: Option<LayoutSections>, // Remembers previous layout
    cached_hex_lines: Vec<String>,         // Retained formatted hex lines
    cached_str_lines: Vec<String>,         // Retained formatted ASCII lines
    cached_address_rows: Vec<String>,      // Retained formatted address rows
}

pub struct MainView<'a> {
    app: &'a UIApp,
    layout: &'a LayoutSections,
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
    ) -> UIApp {
        let active_view = if file_view.is_some() {
            ViewMode::Hex
        } else {
            ViewMode::Welcome
        };
        Self {
            exit: false,
            file_view,
            file_path,
            theme: Theme::default(),
            bindings: KeyBindings::default(),
            active_view,
            welcome_component: WelcomeComponent::new(),
            hex_component: HexViewComponent::default(),
            plain_text_component: PlainTextViewComponent,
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

    pub fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        let mut last_event: Option<Event> = None;
        while !self.exit {
            terminal.draw(|frame| self.render_view(frame, last_event))?;

            if self.active_view == ViewMode::Welcome {
                if crossterm::event::poll(std::time::Duration::from_millis(30))? {
                    last_event = self.handle_events()?;
                } else {
                    self.welcome_component.tick_animation();
                    last_event = None;
                }
            } else {
                last_event = self.handle_events()?;
            }
        }
        Ok(())
    }

    fn render_view(&mut self, frame: &mut Frame, _event_option: Option<Event>) {
        if self.active_view == ViewMode::Welcome {
            self.welcome_component
                .render(frame, &self.theme, &self.bindings);
            return;
        }

        let current_area = frame.area();

        // 1. Detect layout resizing
        if Some(current_area) != self.last_area {
            self.is_dirty = true;
            self.last_area = Some(current_area);
            self.cached_layout = Some(MainView::calculate_layouts(current_area));
        }

        // 2. Refresh viewport size inside the view manager only if dirty
        if self.is_dirty {
            if let Some(ref layout) = self.cached_layout {
                let cols = layout.bytes_per_line;
                let rows = layout.visible_rows;

                self.file_view.as_mut().unwrap().resize(cols, rows);

                let (str_slices, hex_slices) =
                    self.file_view.as_mut().unwrap().split_to_lines(cols);
                self.cached_hex_lines = hex_slices.iter().map(|s| s.to_string()).collect();
                self.cached_str_lines = str_slices.iter().map(|s| s.to_string()).collect();

                self.cached_address_rows = (0..rows)
                    .map(|r| {
                        let start = self.file_view.as_ref().unwrap().row_start_offset(r, cols);
                        let end = start + (cols as u64).saturating_sub(1);
                        format!("{:016x}-{:016x}", start, end)
                    })
                    .collect();
            }
            self.is_dirty = false;
        }

        // 3. Render using pre-computed layout
        if let Some(ref layout) = self.cached_layout {
            let view_widget = MainView { app: self, layout };
            frame.render_widget(&view_widget, current_area);
        }
    }

    fn handle_events(&mut self) -> Result<Option<Event>> {
        match event::read()? {
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                // TODO: (Hristo) Implement a multi-key state accumulator to support complex multi-key Vim combinations (e.g., 'gg', 'dw', '3j').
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

                let active_view_copy = self.active_view;
                let mut ctx = AppContext {
                    exit: &mut self.exit,
                    is_dirty: &mut self.is_dirty,
                    active_view: &mut self.active_view,
                    cols,
                    rows,
                };

                let consumed = match active_view_copy {
                    ViewMode::Welcome => self
                        .welcome_component
                        .handle_key_event(
                            key_event,
                            self.file_view.as_mut(),
                            &self.bindings,
                            &mut ctx,
                        )
                        .map_err(|e| {
                            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                        })?,
                    ViewMode::Hex => self
                        .hex_component
                        .handle_key_event(
                            key_event,
                            self.file_view.as_mut(),
                            &self.bindings,
                            &mut ctx,
                        )
                        .map_err(|e| {
                            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                        })?,
                    ViewMode::PlainText => self
                        .plain_text_component
                        .handle_key_event(
                            key_event,
                            self.file_view.as_mut(),
                            &self.bindings,
                            &mut ctx,
                        )
                        .map_err(|e| {
                            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
                        })?,
                };

                if consumed {
                    Ok(None)
                } else {
                    let action = self
                        .bindings
                        .mappings
                        .get(&(key_event.code, key_event.modifiers));
                    if action == Some(&AppAction::Quit) {
                        self.exit = true;
                        Ok(None)
                    } else {
                        Ok(Some(Event::Key(key_event)))
                    }
                }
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
        let cursor_offset = self.app.hex_component.cursor_offset;
        let file_view = self.app.file_view.as_ref().unwrap();
        let file_path = self.app.file_path.as_ref().unwrap();
        // Title Bar
        let title = Line::from(format!("{}", file_path.display()).bold());
        title
            .centered()
            .style(self.app.theme.title)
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

        let quit_key_raw = self.app.bindings.get_shortcut_string(AppAction::Quit);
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
            Span::styled(left_block, self.app.theme.title.bold().reversed()),
            Span::styled(left_sub, self.app.theme.title),
            Span::styled(padding_str, self.app.theme.title),
            Span::styled(right_str, self.app.theme.title),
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
            if r >= self.app.cached_address_rows.len()
                || r >= self.app.cached_hex_lines.len()
                || r >= self.app.cached_str_lines.len()
            {
                break;
            }
            let y = addr_inner.y + r as u16;
            let cols = self.layout.bytes_per_line;
            let row_start_offset = self
                .app
                .file_view
                .as_ref()
                .unwrap()
                .row_start_offset(r, cols);

            // 1. Draw Address (Dynamic, no magic offsets!)
            let addr_str = &self.app.cached_address_rows[r];
            let text = &addr_str[..addr_str.len().min(addr_inner.width as usize)];
            buf.set_string(addr_inner.x, y, text, self.app.theme.address);

            // 2. Draw Hex view line (Paints section-by-section and styles byte-by-byte!)
            let hex_line = &self.app.cached_hex_lines[r];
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
                                let mut style = self.app.theme.get_style(category);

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
                        buf.set_string(hex_x, y, separator_str, self.app.theme.separator);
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
                            let mut style = self.app.theme.get_style(category);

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
            let str_line = &self.app.cached_str_lines[r];
            let mut str_x = str_inner.x;
            let mut char_idx_in_line = 0;

            for ch in str_line.chars() {
                if (str_x - str_inner.x) >= str_inner.width {
                    break;
                }

                let global_char_idx = (r * cols) + char_idx_in_line;

                let is_continuation = self
                    .app
                    .file_view
                    .as_ref()
                    .unwrap()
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
                    self.app.theme.style_continuation
                } else if ch_str == special_chars::NULL {
                    self.app.theme.style_null
                } else if ch_str == special_chars::OTHER {
                    self.app.theme.style_other
                } else if ch_str == special_chars::NEWLINE
                    || ch_str == special_chars::CR
                    || ch_str == special_chars::TAB
                    || ch_str == special_chars::SPACE
                    || ch_str == special_chars::DEL
                    || special_chars::CONTROL_PICTURES.contains(&ch_str)
                {
                    self.app.theme.style_control
                } else if ch.is_ascii_digit() {
                    self.app.theme.style_digit
                } else if ch.is_ascii_graphic() {
                    self.app.theme.style_printable
                } else {
                    // Multi-byte character like an emoji
                    self.app.theme.style_printable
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
