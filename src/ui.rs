use std::io::Result;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    symbols::border,
    text::{Line, Text},
    widgets::{Block, Paragraph, Row, Table, Widget},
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
    fn from_file<P: AsRef<std::path::Path>>(path: P) -> std::io::Result<Self> {
        // Read the entire file content into a string
        let file = std::fs::File::open(path)?;
        let lines = std::io::BufRead::lines(std::io::BufReader::new(file));
        let mut style_mapping = std::collections::HashMap::new();

        for line_or_err in lines {
            let line = line_or_err?;
            let mut fragments = line.split(" ");
            match fragments.nth(0) {
                Some("hi") => (),
                _ => continue,
            }
            let name = match fragments.nth(0) {
                Some(name) => name,
                _ => continue,
            };

            let values: std::collections::HashMap<String, String> = fragments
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

pub struct UIApp {
    exit: bool,
    file_view: BufferedFileView,
    file_path: std::path::PathBuf,
    theme: Theme,
}

pub struct MainView<'a> {
    file_path: std::path::PathBuf,
    hex_lines: Vec<&'a str>,
    str_lines: Vec<&'a str>,
    theme: &'a Theme,
}

struct LayoutSections {
    header: Rect,
    address: Rect,
    hex_view: Rect,
    str_view: Rect,
    footer: Rect,
}

impl UIApp {
    pub fn new(mut file_view: BufferedFileView, file_path: std::path::PathBuf) -> UIApp {
        Self {
            exit: false,
            file_view,
            file_path,
            theme: Theme::default(),
        }
    }

    pub fn load_theme<P: AsRef<std::path::Path>>(&mut self, path: P) -> Result<&mut Self> {
        self.theme = Theme::from_file(path)?;
        Ok(self)
    }

    pub fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        while !self.exit {
            println!("{:?}", self.theme);
            terminal.draw(|frame| self.update_and_render(frame))?;
            self.handle_events()?;
        }
        Ok(())
    }

    fn update_and_render(&mut self, frame: &mut Frame) {
        let layouts = self.calculate_layouts(frame.area());
        // let (hex_lines, str_lines) = self.file_view.split_to_lines(layouts.hex_view.width as usize);
        let (str_lines, hex_lines) = self.file_view.split_to_lines(14);
        frame.render_widget(
            &MainView {
                file_path: self.file_path.clone(),
                hex_lines,
                str_lines,
                theme: &self.theme,
            },
            frame.area(),
        );
    }

    // fn render(&self, frame: &mut Frame) {
    //     // frame.render_widget("hello world", frame.area());
    //     frame.render_widget(self, frame.area());
    // }

    fn handle_events(&mut self) -> Result<()> {
        if matches!(event::read()?, Event::Key(_)) {
            self.exit = true;
        }
        println!("Break stuff");
        Ok(())
    }

    fn calculate_layouts(&self, area: Rect) -> LayoutSections {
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
                Constraint::Percentage(10),
                Constraint::Percentage(80),
                Constraint::Percentage(20),
            ])
            .split(root_layout[1]);

        LayoutSections {
            header: root_layout[0],
            address: data_layout[0],
            hex_view: data_layout[1],
            str_view: data_layout[2],
            footer: root_layout[1],
        }
    }
}

impl<'a> Widget for &MainView<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let title = Line::from(format!("{}", self.file_path.display()).bold());

        let instructions = Line::from(vec![" Quit ".into(), "<Q> ".blue().bold()]);
        // let block = Block::bordered()
        //     .title(title.centered())
        //     .title_bottom(instructions.centered())
        //     .border_set(border::THICK);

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
                Constraint::Percentage(10),
                Constraint::Percentage(80),
                Constraint::Percentage(20),
            ])
            .split(root_layout[1]);

        title
            .centered()
            .style(self.theme.title_guifg)
            .render(root_layout[0], buf);

        // let counter_text = Text::from(vec![Line::from(vec![
        //     "Value: ".into(),
        //     self.counter.to_string().yellow(),
        // ])]);

        let hex_block = Block::bordered()
            .title("Hex view")
            .border_set(border::THICK);

        // let rows = vec![Row::new(vec!["Row11", "Row12", "Row13"])];
        let mut rows: Vec<Row> = Vec::new();

        for line in &self.hex_lines {
            let row = Row::new(vec![*line]);
            rows.push(row);
        }

        Table::new(
            rows,
            [14, 14, 14], // [
                          //     // + 1 is for padding.
                          //     Constraint::Length(self.longest_item_lens.0 + 1),
                          //     Constraint::Min(self.longest_item_lens.1 + 1),
                          //     Constraint::Min(self.longest_item_lens.2),
                          // ],
        )
        .block(hex_block)
        .render(data_layout[1], buf);

        instructions.render(root_layout[2], buf);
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
