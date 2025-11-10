use std::{collections::HashMap, io::Result};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Text},
    widgets::{Block, BorderType, Borders, Paragraph, Row, Table, Widget},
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

struct LayoutSections {
    header: Rect,
    address: Rect,
    hex_view: Rect,
    str_view: Rect,
    footer: Rect,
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
        // TODO: (Hristo) Load contents based on actual line width in bytes
        // let (hex_lines, str_lines) = self.file_view.split_to_lines(layouts.hex_view.width as usize);
        let (str_lines, hex_lines) = app.file_view.split_to_lines(14);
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
        const ADDRESS_WIDTH_CHAR: u16 = 8 * CHARS_PER_HEX_BYTE;
        const BORDER_CHARS_COUNT: u16 = 2;

        let total_width = area.width;
        let total_height = area.height;

        let num_bytes = 32;

        // TODO: (Hristo) Fix negative overflow - decide how to handle tiny tiny term sizes
        let data_col_size = ((total_width - ADDRESS_WIDTH_CHAR) / 3) - BORDER_CHARS_COUNT;

        let hex_data_col_size = data_col_size * 2;

        println!(
            "{total_width}, {ADDRESS_WIDTH_CHAR}, {data_col_size}, {}, {}",
            data_col_size * 2,
            data_col_size * 3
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
                Constraint::Min(ADDRESS_WIDTH_CHAR),
                Constraint::Length(hex_data_col_size + BORDER_CHARS_COUNT),
                Constraint::Percentage(data_col_size),
            ])
            .split(root_layout[1]);

        LayoutSections {
            header: root_layout[0],
            address: data_layout[0],
            hex_view: data_layout[1],
            str_view: data_layout[2],
            footer: root_layout[2],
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

        // ADDRESS DATA
        let mut rows: Vec<Row> = Vec::new();

        for _ in 0..self.layout.address.height {
            let row = Row::new(vec!["FFFFFFFFFFFFFFFF"]);
            rows.push(row);
        }

        let address_block = Block::default()
            .title("Address")
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_type(BorderType::Thick);

        Table::new(rows, [self.layout.address.width])
            // .header(Row::new(vec!["Address"]))
            .block(address_block)
            .render(self.layout.address, buf);

        // HEX DATA
        let hex_block = Block::bordered()
            .title("Hex view")
            .border_set(border::THICK);

        //
        // let rows = vec![Row::new(vec!["Row11", "Row12", "Row13"])];
        //
        let mut rows: Vec<Row> = Vec::new();

        for line in &self.hex_lines {
            let row = Row::new(vec![*line]);
            rows.push(row);
        }

        Table::new(
            rows,
            [14], // [
                  //     // + 1 is for padding.
                  //     Constraint::Length(self.longest_item_lens.0 + 1),
                  //     Constraint::Min(self.longest_item_lens.1 + 1),
                  //     Constraint::Min(self.longest_item_lens.2),
                  // ],
        )
        .block(hex_block)
        .render(self.layout.hex_view, buf);

        // STR DATA
        let mut rows: Vec<Row> = Vec::new();

        for _ in 0..self.layout.str_view.height {
            let row = Row::new(vec!["FFFFFFFFFFFFFFFF"]);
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
