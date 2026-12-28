//! TUI `gt` Derive / Carve Workbench modal handler and calm overlay renderer (Stage 3B).

use hexing_plugin_sdk::text::{is_bidi_or_zero_width, sanitize_single_line_text};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::{layout_consts, AppAction, InputMode, KeyBindings, Theme};
use crate::engine::EngineStatus;
use crate::picker::PickerComponent;
use crate::transform::{
    parse_tui_derive_input, DeriveSlotRequest, DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
};
use crate::ui::UIApp;
use crate::ui_overlays::ActiveModal;

const DERIVE_MODAL_WIDTH_PCT: u16 = 74;
const DERIVE_MODAL_HEIGHT_LINES: u16 = 8;
const MAX_DERIVE_MODAL_INPUT_BYTES: usize = 512;
const INPUT_PREFIX_COLS: usize = 4;
const MIN_INNER_H_FOR_SYNTAX: usize = 3;
const MIN_INNER_H_FOR_EXAMPLES: usize = 4;

/// Returns the rightmost substring of `text` fitting within `max_cols` display columns,
/// returning `""` when `max_cols == 0` and never leaving an orphaned combining mark at the start.
pub fn tail_fit_display_width(text: &str, max_cols: usize) -> &str {
    if max_cols == 0 {
        return "";
    }
    if text.width() <= max_cols {
        return text;
    }
    let mut start = text.len();
    let mut used = 0usize;
    for (idx, ch) in text.char_indices().rev() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > max_cols {
            break;
        }
        used += w;
        start = idx;
    }
    while let Some(ch) = text[start..].chars().next() {
        if UnicodeWidthChar::width(ch).unwrap_or(0) == 0 {
            start += ch.len_utf8();
        } else {
            break;
        }
    }
    &text[start..]
}

fn build_derive_modal_lines(
    inner_w: usize,
    inner_h: usize,
    theme: &Theme,
    bindings: &KeyBindings,
    input: &str,
    error: Option<&str>,
) -> Vec<Line<'static>> {
    let confirm_key = bindings.get_shortcut_string(AppAction::ConfirmSelection);
    let cancel_key = bindings.get_shortcut_string(AppAction::DismissFinder);
    let safe_input = sanitize_single_line_text(input);
    let visible_input =
        tail_fit_display_width(&safe_input, inner_w.saturating_sub(INPUT_PREFIX_COLS));

    let mut lines = Vec::new();
    if inner_h >= MIN_INNER_H_FOR_SYNTAX {
        lines.push(Line::from(Span::styled(
            "Syntax: [+len | off+len | off..end | off..] step [| step ...] [@label]",
            theme.style_null,
        )));
    }
    if inner_h >= MIN_INNER_H_FOR_EXAMPLES {
        lines.push(Line::from(Span::styled(
            "Ex: +256 xor:5a  |  0x40+512 base64 | gzip @cfg  |  +64 (slice)  |  zlib",
            theme.style_null.italic(),
        )));
    }
    let input_line = if safe_input.is_empty() {
        Line::from(vec![
            Span::styled("> ", theme.title.bold()),
            Span::styled(
                format!("type range/pipeline and press {}", confirm_key),
                theme.empty,
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled("> ", theme.title.bold()),
            Span::styled(visible_input.to_string(), theme.style_other),
            Span::styled("█", theme.title),
        ])
    };
    lines.push(input_line);

    if let Some(err_msg) = error {
        let safe_err = sanitize_single_line_text(err_msg);
        lines.push(Line::from(Span::styled(
            safe_err,
            theme.style_control.bold(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!("{} to derive & focus  |  {} to cancel", confirm_key, cancel_key),
            theme.style_null.italic(),
        )));
    }
    lines
}

/// Renders the centered calm `gt` Derive / Carve Workbench modal overlay.
#[allow(clippy::too_many_arguments)]
pub fn render_derive_modal(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    bindings: &KeyBindings,
    source_slot_label: &str,
    cursor_offset: u64,
    input: &str,
    error: Option<&str>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let horiz = PickerComponent::centered_rect(
        DERIVE_MODAL_WIDTH_PCT,
        layout_consts::HELP_MODAL_HEIGHT_PCT,
        area,
    );
    let modal_h = DERIVE_MODAL_HEIGHT_LINES.min(area.height);
    let modal_y =
        area.y + area.height.saturating_sub(modal_h) / layout_consts::CENTER_HALF_DIVISOR;
    let popup = Rect::new(horiz.x, modal_y, horiz.width, modal_h);

    frame.render_widget(Clear, popup);
    let safe_source = sanitize_single_line_text(source_slot_label);
    let title = format!(
        " Derive / Carve -> derived:// (from {} @ 0x{:08x}) ",
        safe_source, cursor_offset
    );
    let block = Block::bordered().title(title).border_style(theme.title);

    let inner_w = popup
        .width
        .saturating_sub(layout_consts::BLOCK_HORIZONTAL_OVERHEAD) as usize;
    let inner_h = popup
        .height
        .saturating_sub(layout_consts::BLOCK_HORIZONTAL_OVERHEAD) as usize;
    let lines = build_derive_modal_lines(inner_w, inner_h, theme, bindings, input, error);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

impl UIApp {
    /// Opens the `gt` Derive / Carve modal when a Focus Slot is active.
    pub(crate) fn open_derive_modal(&mut self) {
        if self.engine.slots.focus_id().is_none() {
            self.engine.set_status(EngineStatus::ErrorBanner(
                "No file open to derive from".to_string(),
            ));
            self.engine.is_dirty = true;
            self.ui_dirty = true;
            return;
        }
        self.active_modal = ActiveModal::Derive {
            input: String::new(),
            error: None,
        };
        self.input_mode = InputMode::Insert;
        self.ui_dirty = true;
    }

    /// Handles keyboard actions while `ActiveModal::Derive` is active.
    pub(crate) fn handle_derive_modal_action(&mut self, action: AppAction) -> bool {
        match action {
            AppAction::DismissFinder | AppAction::CancelSearch => {
                self.active_modal = ActiveModal::None;
                self.input_mode = InputMode::Normal;
                self.ui_dirty = true;
                true
            }
            AppAction::Backspace => {
                if let ActiveModal::Derive { input, error } = &mut self.active_modal {
                    input.pop();
                    *error = None;
                }
                self.ui_dirty = true;
                true
            }
            AppAction::TypeChar(c) => {
                if !c.is_control() && !is_bidi_or_zero_width(c) {
                    if let ActiveModal::Derive { input, error } = &mut self.active_modal {
                        if input.len() + c.len_utf8() <= MAX_DERIVE_MODAL_INPUT_BYTES {
                            input.push(c);
                            *error = None;
                        }
                    }
                    self.ui_dirty = true;
                }
                true
            }
            AppAction::ConfirmSelection => {
                self.confirm_derive_modal();
                true
            }
            _ => true,
        }
    }

    fn confirm_derive_modal(&mut self) {
        let raw_input = match &self.active_modal {
            ActiveModal::Derive { input, .. } => input.clone(),
            _ => return,
        };
        if self.engine.slots.focus_slot_ref().is_none() {
            self.set_derive_modal_error("No file open to derive from".to_string());
            return;
        }
        let cursor = self.engine.cursor_offset;

        let parsed = match parse_tui_derive_input(&raw_input, cursor) {
            Ok(p) => p,
            Err(err) => {
                self.set_derive_modal_error(err.to_string());
                return;
            }
        };
        let req = DeriveSlotRequest {
            slot_id: None,
            offset: parsed.offset,
            length: parsed.length,
            steps: parsed.steps,
            label: parsed.label,
            focus: true,
            max_output_bytes: DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
        };
        match self.engine.derive_slot(&req) {
            Ok(_) => {
                self.active_modal = ActiveModal::None;
                self.input_mode = InputMode::Normal;
                self.sync_active_slot_layer();
                self.engine.is_dirty = true;
                self.ui_dirty = true;
            }
            Err(err) => {
                self.set_derive_modal_error(err.to_string());
            }
        }
    }

    fn set_derive_modal_error(&mut self, msg: String) {
        if let ActiveModal::Derive { error, .. } = &mut self.active_modal {
            *error = Some(sanitize_single_line_text(&msg));
        }
        self.ui_dirty = true;
    }
}
