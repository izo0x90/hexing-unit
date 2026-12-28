//! Color theme representation and Vim highlight (`hi ...`) parser.
//!
//! Provides [`Theme`] styling for built-in and plugin views, including calibrated
//! high-contrast inline diff styles (`diff_byte` and `active_diff_byte`) that only
//! adopt Vim `DiffChange`/`DiffDelete`/`DiffText` rules when an explicit, visible
//! background (`guibg`) distinct from `Normal` and `guifg` is defined.

use std::collections::HashMap;
use std::path::Path;

use ratatui::style::{Color, Style};

use crate::buffered_file::ByteCategory;

pub const EMBEDDED_DEFAULT_THEME_VIM: &str = include_str!("../assets/shades_of_purple.vim");

const SEARCH_BG_RGB: (u8, u8, u8) = (125, 68, 178);
const INC_SEARCH_FG_RGB: (u8, u8, u8) = (30, 30, 63);
const INC_SEARCH_BG_RGB: (u8, u8, u8) = (255, 255, 3);
const DIFF_BYTE_FG_RGB: (u8, u8, u8) = (255, 210, 215);
const DIFF_BYTE_BG_RGB: (u8, u8, u8) = (105, 30, 42);
const ACTIVE_DIFF_FG_RGB: (u8, u8, u8) = (255, 255, 255);
const ACTIVE_DIFF_BG_RGB: (u8, u8, u8) = (185, 45, 62);
const CONTRAST_DARK_FG_RGB: (u8, u8, u8) = (18, 18, 24);
const CONTRAST_LIGHT_FG_RGB: (u8, u8, u8) = (255, 255, 255);
const MAX_LINK_DEPTH: usize = 16;
const LUMA_R_WEIGHT: u32 = 299;
const LUMA_G_WEIGHT: u32 = 587;
const LUMA_B_WEIGHT: u32 = 114;
const LUMA_DIVISOR: u32 = 1000;
const LUMA_LIGHT_THRESHOLD: u32 = 140;

#[inline]
const fn rgb(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

#[inline]
fn default_diff_byte_style() -> Style {
    Style::default()
        .fg(rgb(DIFF_BYTE_FG_RGB))
        .bg(rgb(DIFF_BYTE_BG_RGB))
}

#[inline]
fn default_active_diff_byte_style() -> Style {
    Style::default()
        .fg(rgb(ACTIVE_DIFF_FG_RGB))
        .bg(rgb(ACTIVE_DIFF_BG_RGB))
        .bold()
}

/// Computes a readable contrasting foreground color when a Vim highlight sets `guibg`
/// without an explicit `guifg`.
fn contrast_fg_for_bg(bg: Color) -> Color {
    match bg {
        Color::Rgb(r, g, b) => {
            let luma = (LUMA_R_WEIGHT * u32::from(r)
                + LUMA_G_WEIGHT * u32::from(g)
                + LUMA_B_WEIGHT * u32::from(b))
                / LUMA_DIVISOR;
            if luma >= LUMA_LIGHT_THRESHOLD {
                rgb(CONTRAST_DARK_FG_RGB)
            } else {
                rgb(CONTRAST_LIGHT_FG_RGB)
            }
        }
        Color::White | Color::Gray | Color::Yellow | Color::LightYellow | Color::LightCyan
        | Color::LightGreen => rgb(CONTRAST_DARK_FG_RGB),
        _ => rgb(CONTRAST_LIGHT_FG_RGB),
    }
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
    pub search: Style,
    pub inc_search: Style,
    pub diff_byte: Style,
    pub active_diff_byte: Style,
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
            search: Style::default().bg(rgb(SEARCH_BG_RGB)),
            inc_search: Style::default()
                .fg(rgb(INC_SEARCH_FG_RGB))
                .bg(rgb(INC_SEARCH_BG_RGB)),
            diff_byte: default_diff_byte_style(),
            active_diff_byte: default_active_diff_byte_style(),
        }
    }
}

impl Theme {
    pub fn get_style(&self, category: ByteCategory) -> Style {
        match category {
            ByteCategory::Null => self.style_null,
            ByteCategory::Digit => self.style_digit,
            ByteCategory::Printable => self.style_printable,
            ByteCategory::Control => self.style_control,
            ByteCategory::Other => self.style_other,
        }
    }

    /// Parses the embedded `assets/shades_of_purple.vim` theme with zero runtime
    /// filesystem dependency on `./assets/shades_of_purple.vim`.
    pub fn default_embedded() -> Self {
        Self::from_str_with_source(
            EMBEDDED_DEFAULT_THEME_VIM,
            "<embedded shades_of_purple.vim>",
        )
        .unwrap_or_default()
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let path_ref = path.as_ref();
        let content = std::fs::read_to_string(path_ref)
            .map_err(|e| format!("{}: {}", path_ref.display(), e))?;
        Self::from_str_with_source(&content, &path_ref.display().to_string())
    }

    pub fn from_str_with_source(content: &str, source_label: &str) -> Result<Self, String> {
        let style_mapping = Self::parse_vim_theme_str(content, source_label)?;
        if style_mapping.is_empty() {
            return Err(format!(
                "{}: theme file contains no valid 'hi' highlight directives",
                source_label
            ));
        }

        let get_color = |group: &str, key: &str| -> Option<Color> {
            let val = style_mapping.get(group)?.get(key)?;
            if val.eq_ignore_ascii_case("NONE") {
                return None;
            }
            std::str::FromStr::from_str(val).ok()
        };

        let normal_bg = get_color("normal", "guibg");
        let title_style = Style::default()
            .fg(get_color("statusline", "guifg").unwrap_or(Color::White))
            .bg(get_color("statusline", "guibg").unwrap_or(Color::Reset));
        let normal_style = Style::default()
            .fg(get_color("normal", "guifg").unwrap_or(Color::Reset))
            .bg(normal_bg.unwrap_or(Color::Reset));
        let linenr_style = Style::default().fg(get_color("linenr", "guifg").unwrap_or(Color::DarkGray));

        let constant_fg = get_color("constant", "guifg").unwrap_or(Color::Yellow);
        let comment_fg = get_color("comment", "guifg").unwrap_or(Color::DarkGray);
        let special_fg = get_color("special", "guifg").unwrap_or(Color::Magenta);
        let string_fg = get_color("string", "guifg").unwrap_or(Color::Green);

        let search_bg = get_color("search", "guibg").unwrap_or(rgb(SEARCH_BG_RGB));
        let mut search_style = Style::default().bg(search_bg);
        if let Some(fg) = get_color("search", "guifg") {
            search_style = search_style.fg(fg);
        }

        let inc_search_style = Style::default()
            .fg(get_color("incsearch", "guifg").unwrap_or(rgb(INC_SEARCH_FG_RGB)))
            .bg(get_color("incsearch", "guibg").unwrap_or(rgb(INC_SEARCH_BG_RGB)));

        let (diff_byte, active_diff_byte) = Self::resolve_diff_styles(&style_mapping, normal_bg);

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
            search: search_style,
            inc_search: inc_search_style,
            diff_byte,
            active_diff_byte,
        })
    }

    /// Resolves `diff_byte` and `active_diff_byte` styles, adopting Vim `DiffChange`/`DiffDelete`
    /// or `DiffText` rules ONLY when:
    /// - an explicit non-`NONE` `guibg` is defined,
    /// - `guibg != Normal.guibg` (so diff highlights remain visibly distinct from Normal),
    /// - `guifg != guibg` (guarding against invisible `DiffDelete` filler rules like Gruvbox/Nord),
    /// - missing `guifg` gets a luminance-contrasting foreground, and
    /// - `diff_byte.bg != active_diff_byte.bg` so active vs inactive runs remain visually distinct.
    fn resolve_diff_styles(
        style_mapping: &HashMap<String, HashMap<String, String>>,
        normal_bg: Option<Color>,
    ) -> (Style, Style) {
        let lookup = |group: &str, key: &str| -> Option<Color> {
            let val = style_mapping.get(group)?.get(key)?;
            if val.eq_ignore_ascii_case("NONE") {
                return None;
            }
            std::str::FromStr::from_str(val).ok()
        };

        let resolve_group = |group: &str, bold: bool| -> Option<Style> {
            let bg = lookup(group, "guibg")?;
            if Some(bg) == normal_bg {
                return None;
            }
            let fg_opt = lookup(group, "guifg");
            if fg_opt == Some(bg) {
                return None;
            }
            let fg = fg_opt.unwrap_or_else(|| contrast_fg_for_bg(bg));
            let s = Style::default().fg(fg).bg(bg);
            Some(if bold { s.bold() } else { s })
        };

        let mut diff_byte = resolve_group("diffchange", false)
            .or_else(|| resolve_group("diffdelete", false))
            .unwrap_or_else(default_diff_byte_style);

        let mut active_diff_byte =
            resolve_group("difftext", true).unwrap_or_else(default_active_diff_byte_style);

        if diff_byte.bg == active_diff_byte.bg {
            diff_byte = default_diff_byte_style();
            active_diff_byte = default_active_diff_byte_style();
        }

        (diff_byte, active_diff_byte)
    }

    fn parse_vim_theme_str(
        content: &str,
        source_label: &str,
    ) -> Result<HashMap<String, HashMap<String, String>>, String> {
        let mut style_mapping: HashMap<String, HashMap<String, String>> = HashMap::new();
        let mut links: Vec<(String, String)> = Vec::new();

        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('"') {
                continue;
            }
            let mut fragments = trimmed.split_whitespace();
            let Some(cmd) = fragments.next() else {
                continue;
            };
            if !matches!(cmd, "hi" | "highlight" | "hi!" | "highlight!") {
                continue;
            }
            let Some(mut name) = fragments.next() else {
                return Err(format!(
                    "{}:{}: incomplete highlight directive (missing group name)",
                    source_label, line_no
                ));
            };
            if name.eq_ignore_ascii_case("default") {
                let Some(next_tok) = fragments.next() else {
                    continue;
                };
                name = next_tok;
            }
            if name.eq_ignore_ascii_case("clear") {
                continue;
            }
            if name.eq_ignore_ascii_case("link") {
                if let (Some(from), Some(to)) = (fragments.next(), fragments.next()) {
                    if !from.starts_with('"') && !to.starts_with('"') {
                        links.push((from.to_lowercase(), to.to_lowercase()));
                    }
                }
                continue;
            }

            let entry = style_mapping.entry(name.to_lowercase()).or_default();
            Self::parse_vim_attrs(fragments, source_label, line_no, entry)?;
        }

        Self::resolve_highlight_links(&mut style_mapping, &links);
        Ok(style_mapping)
    }

    fn parse_vim_attrs<'a>(
        fragments: impl Iterator<Item = &'a str>,
        source_label: &str,
        line_no: usize,
        entry: &mut HashMap<String, String>,
    ) -> Result<(), String> {
        for token in fragments {
            if token.starts_with('"') {
                break;
            }
            let Some((raw_key, value)) = token.split_once('=') else {
                return Err(format!(
                    "{}:{}: invalid highlight attribute '{}' (expected key=value)",
                    source_label, line_no, token
                ));
            };
            let key = raw_key.to_lowercase();
            if matches!(key.as_str(), "guifg" | "guibg")
                && !value.eq_ignore_ascii_case("NONE")
                && <Color as std::str::FromStr>::from_str(value).is_err()
            {
                return Err(format!(
                    "{}:{}: invalid color '{}' for '{}'",
                    source_label, line_no, value, key
                ));
            }
            entry.insert(key, value.to_string());
        }
        Ok(())
    }

    fn resolve_highlight_links(
        style_mapping: &mut HashMap<String, HashMap<String, String>>,
        links: &[(String, String)],
    ) {
        if links.is_empty() {
            return;
        }
        let link_map: HashMap<&str, &str> = links
            .iter()
            .map(|(from, to)| (from.as_str(), to.as_str()))
            .collect();

        for (from, _) in links {
            if style_mapping
                .get(from)
                .is_some_and(|attrs| !attrs.is_empty())
            {
                continue;
            }
            let mut cur = from.as_str();
            for _ in 0..MAX_LINK_DEPTH {
                let Some(&next) = link_map.get(cur) else {
                    break;
                };
                if next.eq_ignore_ascii_case("none") {
                    break;
                }
                if let Some(target_attrs) = style_mapping.get(next).filter(|m| !m.is_empty()) {
                    style_mapping.insert(from.clone(), target_attrs.clone());
                    break;
                }
                cur = next;
            }
        }
    }
}
