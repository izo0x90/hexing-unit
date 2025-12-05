use std::{collections::HashMap, io::Result};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Text},
    widgets::{Block, BorderType, Borders, Padding, Paragraph, Row, Table, Widget},
};

use crate::buffered_file::BufferedFileView;

#[derive(Debug)]
pub struct Theme {
    pub title_guifg: ratatui::style::Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            title_guifg: ratatui::style::Color::White,
        }
    }
}

impl Theme {
    const HIGHLIGHT_CMD_STR: &'static str = "hi";

    fn from_file<P: AsRef<std::path::Path>>(path: P) -> std::io::Result<Self> {
        // Read the entire file content into a string
        let file = std::fs::File::open(path)?;
        let lines = std::io::BufRead::lines(std::io::BufReader::new(file));
        let mut style_mapping = HashMap::new();

        for line_or_err in lines {
            let line = line_or_err?;
            let mut fragments = line.split(" ");
            match fragments.nth(0) {
                Some(Self::HIGHLIGHT_CMD_STR) => (),
                _ => continue,
            }
            let name = match fragments.nth(0) {
                Some(name) => name,
                _ => continue,
            };

            let values: HashMap<String, String> = fragments
                .filter_map(|token| match token.split_once("=") {
                    Some((key, value)) => Some((key.to_string(), value.to_string())),
                    _ => None,
                })
                .collect();

            style_mapping.insert(name.to_lowercase(), values);
            // println!("{:?}", style_mapping);
        }
        let col: ratatui::style::Color = std::str::FromStr::from_str(
            style_mapping
                .get("statusline")
                .unwrap()
                .get("guifg")
                .unwrap(),
        )
        .unwrap();
        println!("{:?}", col);

        Ok(Self {
            title_guifg: std::str::FromStr::from_str(
                style_mapping
                    .get("statusline")
                    .unwrap()
                    .get("guifg")
                    .unwrap(),
            )
            .unwrap(),
        })
    }
}

#[derive(Debug)]
struct BindingsConfigItem {
    action_name: String,
    action_key: KeyCode,
    modifier_keys: KeyModifiers,
}

struct BindingsConfig {
    binding_items: Vec<BindingsConfigItem>,
}

impl Default for BindingsConfig {
    fn default() -> BindingsConfig {
        BindingsConfig {
            binding_items: vec![BindingsConfigItem {
                action_name: "action_quit".to_string(),
                action_key: KeyCode::Char('q'),
                modifier_keys: KeyModifiers::NONE,
            }],
        }
    }
}

type BindingsMap = HashMap<KeyModifiers, HashMap<KeyCode, fn(&mut UIApp)>>;

pub struct UIApp {
    exit: bool,
    file_view: BufferedFileView,
    file_path: std::path::PathBuf,
    theme: Theme,
    key_map: BindingsMap,
}

pub struct MainView<'a> {
    file_path: std::path::PathBuf,
    hex_lines: Vec<&'a str>,
    str_lines: Vec<&'a str>,
    theme: &'a Theme,
    layout: LayoutSections,
}

struct DataTableSection {
    total_length_bytes: usize,
    total_length: u16,
    section_length: u16,
    count: u16,
}

struct DataTableSections {
    hex_view: DataTableSection,
}

struct LayoutSections {
    header: Rect,
    address: Rect,
    hex_view: Rect,
    str_view: Rect,
    footer: Rect,
    data_tables: DataTableSections,
}

impl UIApp {
    const ACTION_NAME_QUIT: &'static str = "action_quit";

    pub fn new(mut file_view: BufferedFileView, file_path: std::path::PathBuf) -> UIApp {
        Self {
            exit: false,
            file_view,
            file_path,
            theme: Theme::default(),
            key_map: Self::build_bindings(),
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
            last_event = self.handle_events()?;
        }
        Ok(())
    }

    fn render_view(&mut self, frame: &mut Frame, event_option: Option<Event>) {
        let view_widget = MainView::new(frame, self);
        if let Some(event) = event_option {
            println!("{:?}", event);
        }
        frame.render_widget(&view_widget, frame.area());
    }

    fn handle_events(&mut self) -> Result<Option<Event>> {
        match event::read()? {
            // it's important to check that the event is a key press event as
            // crossterm also emits key release and repeat events on Windows.
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                let passthrough_even = self.handle_key_event(key_event)?;
                Ok(passthrough_even)
            }
            event => Ok(Some(event)),
        }
    }

    fn build_bindings() -> BindingsMap {
        // TODO: (Hristo) Handle subviews bindings
        let config = BindingsConfig::default();
        let mut key_map: BindingsMap = HashMap::new();

        for item in config.binding_items {
            if item.action_name.as_str() == Self::ACTION_NAME_QUIT {
                let modifier_map = key_map.entry(item.modifier_keys).or_default();
                modifier_map.insert(item.action_key, Self::action_quit);
            }
        }

        key_map
    }

    fn handle_key_event(&mut self, key_event: KeyEvent) -> Result<Option<Event>> {
        if let Some(modifier_map) = self.key_map.get(&key_event.modifiers)
            && let Some(action_fn) = modifier_map.get(&key_event.code)
        {
            action_fn(self);
            return Ok(None);
        }

        Ok(Some(Event::Key(key_event)))
    }

    fn action_quit(&mut self) {
        self.exit = true;
    }
}

impl<'a> MainView<'a> {
    fn new(frame: &mut Frame, app: &'a mut UIApp) -> Self {
        let layout = Self::calculate_layouts(frame.area());
        let (str_lines, hex_lines) = app
            .file_view
            .split_to_lines(layout.data_tables.hex_view.total_length_bytes);
        MainView {
            file_path: app.file_path.clone(),
            hex_lines,
            str_lines,
            theme: &app.theme,
            layout,
        }
    }

    fn calculate_layouts(area: Rect) -> LayoutSections {
        // TODO: (Hristo) Extract shared constants to module
        const CHARS_PER_HEX_BYTE: u16 = 2;
        const MAX_BYTES_PER_UTF8_CHAR: u16 = 4;

        const ADDRESS_SEPARATOR_WIDTH_CHAR: u16 = 1;
        const ADDRESS_SECTION_WIDTH_CHAR: u16 = 4;
        const ADDRESS_SECTION_COUNT: u16 = 2;
        const ADDRESS_WIDTH_CHAR: u16 =
            (ADDRESS_SECTION_WIDTH_CHAR * ADDRESS_SECTION_COUNT * CHARS_PER_HEX_BYTE)
                + ADDRESS_SEPARATOR_WIDTH_CHAR * (ADDRESS_SECTION_COUNT - 1);

        const BORDER_CHARS_COUNT: u16 = 2;

        const HEX_VIEW_SEPARATOR_WIDTH_CHAR: u16 = 1;
        const HEX_VIEW_SECTION_WIDTH_BYTES: u16 = 2;
        const HEX_VIEW_SECTION_WIDTH_CHAR: u16 = HEX_VIEW_SECTION_WIDTH_BYTES * CHARS_PER_HEX_BYTE;

        // TODO: (Hristo) when this config is extracted this should be a load time check
        assert!(HEX_VIEW_SECTION_WIDTH_CHAR.is_multiple_of(2));

        let total_width = area.width;
        let total_height = area.height;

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
            data_tables: DataTableSections {
                hex_view: DataTableSection {
                    count: hex_section_count,
                    section_length: HEX_VIEW_SECTION_WIDTH_CHAR,
                    total_length: hex_data_col_size,
                    total_length_bytes: hex_data_col_size.saturating_div(CHARS_PER_HEX_BYTE)
                        as usize,
                },
            },
        }
    }
}

impl<'a> Widget for &MainView<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        // TODO: (Hristo) Add ellipsis to file path based on width
        let title = Line::from(format!("{}", self.file_path.display()).bold());

        let instructions = Line::from(vec![" Quit ".into(), "<Q> ".blue().bold()]);
        // let block = Block::bordered()
        //     .title(title.centered())
        //     .title_bottom(instructions.centered())
        //     .border_set(border::THICK);

        // let root_layout = Layout::default()
        //     .direction(ratatui::layout::Direction::Vertical)
        //     .constraints(vec![
        //         Constraint::Length(1),
        //         Constraint::Min(1),
        //         Constraint::Length(1),
        //     ])
        //     .split(area);
        //
        // let data_layout = Layout::default()
        //     .direction(ratatui::layout::Direction::Horizontal)
        //     .constraints(vec![
        //         Constraint::Percentage(10),
        //         Constraint::Percentage(80),
        //         Constraint::Percentage(20),
        //     ])
        //     .split(root_layout[1]);

        // Header
        title
            .centered()
            .style(self.theme.title_guifg)
            .render(self.layout.header, buf);

        // let counter_text = Text::from(vec![Line::from(vec![
        //     "Value: ".into(),
        //     self.counter.to_string().yellow(),
        // ])]);

        // FAUX DATA GENERATION
        let digits = "0123456789";
        let cycling_chars = digits.chars().cycle();

        // ADDRESS DATA
        let mut rows: Vec<Row> = Vec::new();

        for _ in 0..self.layout.address.height {
            let row = Row::new(vec!["12345678", "-", "12345678"]);
            rows.push(row);
        }

        let address_block = Block::default()
            .title("Address")
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_type(BorderType::Thick);

        let address_half_width_char = (self.layout.address.width - 1) / 2;

        Table::new(
            rows,
            [
                Constraint::Length(address_half_width_char),
                Constraint::Length(1),
                Constraint::Length(address_half_width_char),
            ],
        )
        .column_spacing(0)
        // .header(Row::new(vec!["Address"]))
        .block(address_block)
        .render(self.layout.address, buf);

        // HEX DATA
        let hex_block = Block::bordered()
            .title("Hex view")
            .border_set(border::THICK);

        // let mut rows: Vec<Row> = Vec::new();
        //
        // for line in &self.hex_lines {
        //     let row = Row::new(vec![*line]);
        //     rows.push(row);
        // }

        let mut rows: Vec<Row> = Vec::new();
        let mut col_sizes: Vec<u16> =
            Vec::with_capacity(self.layout.data_tables.hex_view.count as usize * 2);

        let mut fux_data: String = cycling_chars
            .take(
                (self.layout.data_tables.hex_view.count
                    * self.layout.data_tables.hex_view.section_length) as usize,
            )
            .collect();
        fux_data.pop();
        fux_data.push('E');

        // println!("{fux_data}");
        let separator = "-";

        // TODO: (Hristo) Fix allocations everywhere we build tables
        // for _ in 0..self.layout.hex_view.height {
        for line in &self.hex_lines {
            let mut sliced_row_data: Vec<&str> =
                Vec::with_capacity(self.layout.data_tables.hex_view.count as usize);
            let mut section_slice_start_byte_idx = 0;

            for (char_count, (byte_index, _)) in line.char_indices().enumerate() {
                if char_count > 0
                    && (char_count % self.layout.data_tables.hex_view.section_length as usize) == 0
                {
                    sliced_row_data.push(&line[section_slice_start_byte_idx..byte_index]);
                    sliced_row_data.push(separator);
                    section_slice_start_byte_idx = byte_index;
                }
            }
            sliced_row_data.push(&line[section_slice_start_byte_idx..]);

            // println!("sections {}, data in chars {}", sliced_row_data.len(), line.len());

            let row = Row::new(sliced_row_data);
            rows.push(row);
        }

        for _ in 0..self.layout.data_tables.hex_view.count {
            col_sizes.push(self.layout.data_tables.hex_view.section_length);
            col_sizes.push(1);
        }
        col_sizes.pop();

        Table::new(
            rows,
            col_sizes,
            // [self.layout.hex_view.width],
            // [
            //     // + 1 is for padding.
            //     Constraint::Length(self.longest_item_lens.0 + 1),
            //     Constraint::Min(self.longest_item_lens.1 + 1),
            //     Constraint::Min(self.longest_item_lens.2),
            // ],
        )
        .column_spacing(0)
        .block(hex_block)
        .render(self.layout.hex_view, buf);

        // STR DATA
        let mut rows: Vec<Row> = Vec::new();

        // let fux_data: String = std::iter::repeat_n('S', self.layout.str_view.width as usize).collect();
        // for _ in 0..self.layout.str_view.height {
        //     let row = Row::new(vec![fux_data.as_str()]);
        //     rows.push(row);
        // }
        //
        for line in &self.str_lines {
            let row = Row::new(vec![*line]);
            rows.push(row);
        }

        let str_block = Block::default()
            .title("String view")
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_type(BorderType::Thick);

        Table::new(rows, [self.layout.str_view.width])
            .block(str_block)
            .render(self.layout.str_view, buf);

        //Footer
        instructions.render(self.layout.footer, buf);
        //
        // Paragraph::new(counter_text)
        //     .centered()
        //     .block(block)
        //     .render(area, buf);
    }
}

impl Widget for &UIApp {
    fn render(self, area: Rect, buf: &mut Buffer) {}
}
