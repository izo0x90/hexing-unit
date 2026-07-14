use crate::buffered_file::ByteCategory;
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::{Color, Style};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Welcome,
    Hex,
    PlainText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppAction {
    Quit,
    MoveCursorLeft,
    MoveCursorRight,
    MoveCursorUp,
    MoveCursorDown,
    ScrollDownPage,
    ScrollUpPage,
    ScrollToTop,
    ScrollToBottom,
    ToggleViewMode,
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub title: Style,
    pub address: Style,
    pub style_null: Style,
    pub style_digit: Style,
    pub style_printable: Style,
    pub style_control: Style,
    pub style_other: Style,
    pub style_continuation: Style,
    pub separator: Style,
    pub empty: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            title: Style::default().fg(Color::White).bold(),
            address: Style::default().fg(Color::DarkGray),
            style_null: Style::default().fg(Color::DarkGray),
            style_digit: Style::default().fg(Color::Yellow),
            style_printable: Style::default().fg(Color::Green),
            style_control: Style::default().fg(Color::Magenta),
            style_other: Style::default().fg(Color::Reset),
            style_continuation: Style::default().fg(Color::DarkGray),
            separator: Style::default().fg(Color::DarkGray),
            empty: Style::default().fg(Color::DarkGray),
        }
    }
}

impl Theme {
    const HIGHLIGHT_CMD_STR: &'static str = "hi";

    pub fn get_style(&self, category: ByteCategory) -> Style {
        match category {
            ByteCategory::Null => self.style_null,
            ByteCategory::Digit => self.style_digit,
            ByteCategory::Printable => self.style_printable,
            ByteCategory::Control => self.style_control,
            ByteCategory::Other => self.style_other,
        }
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let lines = io::BufRead::lines(BufReader::new(file));
        let mut style_mapping = HashMap::new();

        for line_or_err in lines {
            let line = line_or_err?;
            let mut fragments = line.split_whitespace();
            match fragments.next() {
                Some(Self::HIGHLIGHT_CMD_STR) => (),
                _ => continue,
            }
            let name = match fragments.next() {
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
        }

        let get_color = |group: &str, key: &str| -> Option<Color> {
            let val = style_mapping.get(group)?.get(key)?;
            std::str::FromStr::from_str(val).ok()
        };

        let title_fg = get_color("statusline", "guifg").unwrap_or(Color::White);
        let title_bg = get_color("statusline", "guibg").unwrap_or(Color::Reset);
        let title_style = Style::default().fg(title_fg).bg(title_bg);

        let normal_fg = get_color("normal", "guifg").unwrap_or(Color::Reset);
        let normal_bg = get_color("normal", "guibg").unwrap_or(Color::Reset);
        let normal_style = Style::default().fg(normal_fg).bg(normal_bg);

        let linenr_fg = get_color("linenr", "guifg").unwrap_or(Color::DarkGray);
        let linenr_style = Style::default().fg(linenr_fg);

        let constant_fg = get_color("constant", "guifg").unwrap_or(Color::Yellow);
        let comment_fg = get_color("comment", "guifg").unwrap_or(Color::DarkGray);
        let special_fg = get_color("special", "guifg").unwrap_or(Color::Magenta);
        let string_fg = get_color("string", "guifg").unwrap_or(Color::Green);

        Ok(Self {
            title: title_style,
            address: linenr_style,
            style_null: Style::default().fg(comment_fg),
            style_digit: Style::default().fg(constant_fg),
            style_printable: Style::default().fg(string_fg),
            style_control: Style::default().fg(special_fg),
            style_other: normal_style,
            style_continuation: Style::default().fg(comment_fg),
            separator: Style::default().fg(comment_fg),
            empty: Style::default().fg(comment_fg),
        })
    }
}

pub struct KeyBindings {
    pub mappings: HashMap<(KeyCode, KeyModifiers), AppAction>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        let mut map = HashMap::new();
        // Standard Vim Nav Defaults
        map.insert(
            (KeyCode::Char('h'), KeyModifiers::NONE),
            AppAction::MoveCursorLeft,
        );
        map.insert(
            (KeyCode::Char('l'), KeyModifiers::NONE),
            AppAction::MoveCursorRight,
        );
        map.insert(
            (KeyCode::Char('k'), KeyModifiers::NONE),
            AppAction::MoveCursorUp,
        );
        map.insert(
            (KeyCode::Char('j'), KeyModifiers::NONE),
            AppAction::MoveCursorDown,
        );

        map.insert(
            (KeyCode::Char('d'), KeyModifiers::CONTROL),
            AppAction::ScrollDownPage,
        );
        map.insert(
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
            AppAction::ScrollUpPage,
        );

        map.insert(
            (KeyCode::Char('g'), KeyModifiers::NONE),
            AppAction::ScrollToTop,
        );
        map.insert(
            (KeyCode::Char('G'), KeyModifiers::SHIFT),
            AppAction::ScrollToBottom,
        );

        map.insert((KeyCode::Char('q'), KeyModifiers::NONE), AppAction::Quit);
        map.insert(
            (KeyCode::Char('v'), KeyModifiers::NONE),
            AppAction::ToggleViewMode,
        );
        Self { mappings: map }
    }
}

impl KeyBindings {
    pub fn from_file<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut bindings = Self::default(); // Start with defaults, override custom ones

        for line_result in reader.lines() {
            let line = line_result?;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('"') {
                continue; // Skip empty lines and Vim comments
            }

            let fragments: Vec<&str> = trimmed.split_whitespace().collect();
            if fragments.len() >= 3 && fragments[0] == "map" {
                let key_str = fragments[1];
                let action_str = fragments[2];

                if let (Some(key_code_mods), Some(action)) = (
                    Self::parse_key_combo(key_str),
                    Self::parse_action(action_str),
                ) {
                    bindings.mappings.insert(key_code_mods, action);
                }
            }
        }
        Ok(bindings)
    }

    /// Translates key syntax like "<C-d>" -> (KeyCode::Char('d'), KeyModifiers::CONTROL)
    fn parse_key_combo(key: &str) -> Option<(KeyCode, KeyModifiers)> {
        if key.starts_with('<') && key.ends_with('>') {
            let inner = &key[1..key.len() - 1];
            if inner.starts_with("C-") && inner.len() == 3 {
                let c = inner.chars().nth(2)?;
                Some((KeyCode::Char(c), KeyModifiers::CONTROL))
            } else if inner.starts_with("S-") && inner.len() == 3 {
                let c = inner.chars().nth(2)?;
                Some((KeyCode::Char(c), KeyModifiers::SHIFT))
            } else {
                None
            }
        } else {
            let c = key.chars().next()?;
            if c.is_uppercase() {
                Some((KeyCode::Char(c), KeyModifiers::SHIFT))
            } else {
                Some((KeyCode::Char(c), KeyModifiers::NONE))
            }
        }
    }

    /// Maps action strings to our abstract AppAction enum
    fn parse_action(action: &str) -> Option<AppAction> {
        match action {
            "Quit" => Some(AppAction::Quit),
            "MoveCursorLeft" => Some(AppAction::MoveCursorLeft),
            "MoveCursorRight" => Some(AppAction::MoveCursorRight),
            "MoveCursorUp" => Some(AppAction::MoveCursorUp),
            "MoveCursorDown" => Some(AppAction::MoveCursorDown),
            "ScrollDownPage" => Some(AppAction::ScrollDownPage),
            "ScrollUpPage" => Some(AppAction::ScrollUpPage),
            "ScrollToTop" => Some(AppAction::ScrollToTop),
            "ScrollToBottom" => Some(AppAction::ScrollToBottom),
            "ToggleViewMode" => Some(AppAction::ToggleViewMode),
            _ => None,
        }
    }

    /// Returns the human-readable shortcut string bound to an action,
    /// formatted strictly in standard Vimrc notation (e.g., "<C-d>", "<S-g>", "q").
    pub fn get_shortcut_string(&self, action: AppAction) -> String {
        for (key, act) in &self.mappings {
            if *act == action {
                return Self::format_shortcut_vim(key.0, key.1);
            }
        }
        "Unbound".to_string()
    }

    /// Formats KeyCodes and modifiers back into standard Vim notation.
    fn format_shortcut_vim(code: KeyCode, mods: KeyModifiers) -> String {
        let has_ctrl = mods.contains(KeyModifiers::CONTROL);
        let has_shift = mods.contains(KeyModifiers::SHIFT);

        if has_ctrl {
            if let KeyCode::Char(c) = code {
                return format!("<C-{}>", c);
            }
        }

        if has_shift {
            if let KeyCode::Char(c) = code {
                return format!("<S-{}>", c.to_ascii_lowercase());
            }
        }

        match code {
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            KeyCode::Backspace => "Backspace".to_string(),
            KeyCode::Left => "Left".to_string(),
            KeyCode::Right => "Right".to_string(),
            KeyCode::Up => "Up".to_string(),
            KeyCode::Down => "Down".to_string(),
            KeyCode::PageUp => "PgUp".to_string(),
            KeyCode::PageDown => "PgDn".to_string(),
            _ => "?".to_string(),
        }
    }
}

impl AppAction {
    /// Returns the brief, context-free functional description of this action.
    pub fn description(&self) -> &'static str {
        match self {
            AppAction::Quit => "Exit Viewer",
            AppAction::MoveCursorLeft => "Move Cursor Left",
            AppAction::MoveCursorRight => "Move Cursor Right",
            AppAction::MoveCursorUp => "Move Cursor Up",
            AppAction::MoveCursorDown => "Move Cursor Down",
            AppAction::ScrollDownPage => "Scroll Down Half Page",
            AppAction::ScrollUpPage => "Scroll Up Half Page",
            AppAction::ScrollToTop => "Jump to Top of File",
            AppAction::ScrollToBottom => "Jump to Bottom of File",
            AppAction::ToggleViewMode => "Toggle Hex / Plain Text",
        }
    }
}
