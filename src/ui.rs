use std::io::Result;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    DefaultTerminal, Frame,
    buffer::Buffer,
    layout::Rect,
    style::Stylize,
    symbols::border,
    text::{Line, Text},
    widgets::{Block, Paragraph, Row, Table, Widget},
};

use crate::buffered_file::BufferedFileView;

struct UIApp {
    exit: bool,
    file_view: BufferedFileView,
}

impl UIApp {
    fn run(&mut self, mut terminal: DefaultTerminal) -> Result<()> {
        while !self.exit {
            terminal.draw(|frame| self.render(frame))?;
            self.handle_events()?;
        }
        Ok(())
    }

    fn render(&self, frame: &mut Frame) {
        // frame.render_widget("hello world", frame.area());
        frame.render_widget(self, frame.area());
    }

    fn handle_events(&mut self) -> Result<()> {
        if matches!(event::read()?, Event::Key(_)) {
            self.exit = true;
        }
        Ok(())
    }
}

impl Widget for &UIApp {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let title = Line::from(" Counter App Tutorial ".bold());
        let instructions = Line::from(vec![
            " Decrement ".into(),
            "<Left>".blue().bold(),
            " Increment ".into(),
            "<Right>".blue().bold(),
            " Quit ".into(),
            "<Q> ".blue().bold(),
        ]);
        let block = Block::bordered()
            .title(title.centered())
            .title_bottom(instructions.centered())
            .border_set(border::THICK);

        // let counter_text = Text::from(vec![Line::from(vec![
        //     "Value: ".into(),
        //     self.counter.to_string().yellow(),
        // ])]);

        let rows = vec![Row::new(vec!["Row11", "Row12", "Row13"])];
        Table::new(
            rows,
            [7, 7, 7], // [
                       //     // + 1 is for padding.
                       //     Constraint::Length(self.longest_item_lens.0 + 1),
                       //     Constraint::Min(self.longest_item_lens.1 + 1),
                       //     Constraint::Min(self.longest_item_lens.2),
                       // ],
        )
        .block(block)
        .render(area, buf);

        // Paragraph::new(counter_text)
        //     .centered()
        //     .block(block)
        //     .render(area, buf);
    }
}
