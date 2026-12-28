//! Stage 7 TUI overlay widgets, modal state, shared viewport navigation controller,
//! pure idle-CPU poll scheduling, and live `&KeyBindings`-driven help & which-key rendering.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::config::{AppAction, InputMode, KeyBindings, Theme, layout_consts};
use crate::engine::EngineStatus;
use crate::picker::PickerComponent;
use crate::buffered_file::size::parse_offset_or_size;
use crate::ui::{AppContext, AppLayer, AppSignal, UIApp};

/// Single source of truth for top-most interactive TUI modal state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActiveModal {
    #[default]
    None,
    Help {
        scroll: u16,
    },
    Goto {
        input: String,
        error: Option<String>,
    },
    CrossSlotSearch {
        input: String,
        error: Option<String>,
    },
    Derive {
        input: String,
        error: Option<String>,
    },
}

impl ActiveModal {
    pub fn is_open(&self) -> bool {
        !matches!(self, ActiveModal::None)
    }

    pub fn is_text_input(&self) -> bool {
        matches!(
            self,
            ActiveModal::Goto { .. }
                | ActiveModal::CrossSlotSearch { .. }
                | ActiveModal::Derive { .. }
        )
    }
}

/// Shared viewport cursor & scroll controller used by `HexViewComponent`,
/// `PlainTextViewComponent`, and `PluginTuiView` to eliminate duplicated navigation logic.
pub struct ViewportNavController;

impl ViewportNavController {
    pub fn sync_local_cursor(
        local_row: &mut usize,
        local_col: &mut usize,
        global_cursor_offset: u64,
        view_start_offset: u64,
        cols: usize,
    ) {
        if cols > 0 && global_cursor_offset >= view_start_offset {
            let relative = (global_cursor_offset - view_start_offset) as usize;
            *local_row = relative / cols;
            *local_col = relative % cols;
        } else {
            *local_row = 0;
            *local_col = 0;
        }
    }

    pub fn handle_view_action(
        local_row: &mut usize,
        local_col: &mut usize,
        action: &AppAction,
        ctx: &mut AppContext,
    ) -> bool {
        if action == &AppAction::Quit {
            ctx.emit(AppSignal::Quit);
            return true;
        }
        if action == &AppAction::ToggleViewMode {
            ctx.emit(AppSignal::ToggleViewMode);
            return true;
        }
        if Self::handle_cursor_action(local_row, local_col, action, ctx) {
            return true;
        }
        Self::handle_scroll_action(action, ctx)
    }

    fn handle_cursor_action(
        local_row: &mut usize,
        local_col: &mut usize,
        action: &AppAction,
        ctx: &mut AppContext,
    ) -> bool {
        let cols = ctx.cols;
        let rows = ctx.rows;
        match action {
            AppAction::MoveCursorLeft => {
                if *local_col > 0 {
                    *local_col -= 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else if *local_row > 0 {
                    *local_row -= 1;
                    *local_col = cols.saturating_sub(1);
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::slide_up_line());
                }
                true
            }
            AppAction::MoveCursorRight => {
                if *local_col + 1 < cols {
                    *local_col += 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else if *local_row + 1 < rows {
                    *local_row += 1;
                    *local_col = 0;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::slide_down_line());
                }
                true
            }
            AppAction::MoveCursorUp => {
                if *local_row > 0 {
                    *local_row -= 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::slide_up_row(cols));
                }
                true
            }
            AppAction::MoveCursorDown => {
                if *local_row + 1 < rows {
                    *local_row += 1;
                    ctx.emit(AppSignal::MarkDirty);
                } else {
                    ctx.emit(AppSignal::slide_down_row(cols));
                }
                true
            }
            _ => false,
        }
    }

    fn handle_scroll_action(action: &AppAction, ctx: &mut AppContext) -> bool {
        let cols = ctx.cols;
        let rows = ctx.rows;
        match action {
            AppAction::ScrollDownPage => {
                ctx.emit(AppSignal::slide_down_page(rows, cols));
                true
            }
            AppAction::ScrollUpPage => {
                ctx.emit(AppSignal::slide_up_page(rows, cols));
                true
            }
            AppAction::ScrollToTop => {
                ctx.emit(AppSignal::JumpToOffset(0));
                true
            }
            AppAction::ScrollToBottom => {
                ctx.emit(AppSignal::JumpToOffset(u64::MAX));
                true
            }
            AppAction::JumpToBufferTop => {
                ctx.emit(AppSignal::JumpToBufferTop);
                true
            }
            AppAction::JumpToBufferBottom => {
                ctx.emit(AppSignal::JumpToBufferBottom);
                true
            }
            _ => false,
        }
    }
}

/// Parses a `:` Goto Offset prompt string into a clamped byte offset.
///
/// Supports:
/// - Absolute offsets: `0x1000`, `4096`, `4KiB`, `1MB`
/// - Relative offsets: `+64`, `-0x10`, `+4KiB`
/// - Percentage jumps: `0%`..=`100%`
pub fn parse_goto_offset_input(
    raw: &str,
    current_cursor: u64,
    file_size: u64,
) -> std::result::Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter an offset (e.g. 0x100, 4096, 4KiB, +64, -16, 50%)".to_string());
    }
    let max_offset = file_size.saturating_sub(1);

    if let Some(pct_raw) = trimmed.strip_suffix('%') {
        let pct_trimmed = pct_raw.trim();
        if !pct_trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            return Err(format!("Invalid percentage '{}'", trimmed));
        }
        let pct = pct_trimmed
            .parse::<u64>()
            .map_err(|_| format!("Invalid percentage '{}'", trimmed))?;
        let clamped_pct = pct.min(layout_consts::PERCENT_SCALE_U64);
        let target = ((max_offset as u128 * clamped_pct as u128)
            / layout_consts::PERCENT_SCALE_U64 as u128) as u64;
        return Ok(target.min(max_offset));
    }

    if let Some(rest) = trimmed.strip_prefix('+') {
        let delta = parse_offset_or_size(rest.trim())
            .map_err(|e| format!("Invalid relative offset '{}': {}", trimmed, e))?;
        return Ok(current_cursor.saturating_add(delta).min(max_offset));
    }

    if let Some(rest) = trimmed.strip_prefix('-') {
        let delta = parse_offset_or_size(rest.trim())
            .map_err(|e| format!("Invalid relative offset '{}': {}", trimmed, e))?;
        return Ok(current_cursor.saturating_sub(delta).min(max_offset));
    }

    let abs = parse_offset_or_size(trimmed)
        .map_err(|e| format!("Invalid offset '{}': {}", trimmed, e))?;
    Ok(abs.min(max_offset))
}

/// Inputs governing whether the TUI event loop should block indefinitely (`None` -> 0% idle CPU)
/// or wake up after a bounded `Duration`.
#[derive(Debug, Clone, Copy)]
pub struct PollScheduleInputs {
    pub has_welcome_animation: bool,
    pub is_searching: bool,
    pub has_pending_chord: bool,
    pub has_ambiguous_fallback: bool,
    pub chord_elapsed: Option<Duration>,
    pub which_key_visible: bool,
    pub which_key_delay_ms: u64,
    pub key_chord_timeout_ms: u64,
}

/// Computes the exact event poll timeout for the TUI main loop.
///
/// Returns `None` when completely idle (no Welcome animation, no active search worker,
/// no pending which-key hint delay, no ambiguous chord fallback timer) so the event loop
/// blocks on `crossterm::event::read()` with **0.0% idle CPU**.
pub fn next_poll_timeout(inputs: PollScheduleInputs) -> Option<Duration> {
    let mut best: Option<Duration> = None;
    let mut consider = |candidate: Duration| {
        best = Some(match best {
            Some(prev) => prev.min(candidate),
            None => candidate,
        });
    };

    if inputs.has_welcome_animation {
        consider(Duration::from_millis(layout_consts::ANIMATION_TICK_RATE_MS));
    }
    if inputs.is_searching {
        consider(Duration::from_millis(layout_consts::SEARCH_POLL_MS));
    }
    if inputs.has_ambiguous_fallback {
        let limit = Duration::from_millis(inputs.key_chord_timeout_ms);
        let rem = inputs
            .chord_elapsed
            .map(|e| limit.saturating_sub(e))
            .unwrap_or(limit);
        consider(rem.max(Duration::from_millis(1)));
    }
    if inputs.has_pending_chord && !inputs.has_ambiguous_fallback && !inputs.which_key_visible {
        let delay = Duration::from_millis(inputs.which_key_delay_ms);
        let rem = inputs
            .chord_elapsed
            .map(|e| delay.saturating_sub(e))
            .unwrap_or(delay);
        consider(rem.max(Duration::from_millis(1)));
    }

    best
}

const HELP_GROUPS: &[(&str, &[AppAction])] = &[
    (
        "Navigation",
        &[
            AppAction::MoveCursorLeft,
            AppAction::MoveCursorDown,
            AppAction::MoveCursorUp,
            AppAction::MoveCursorRight,
            AppAction::ScrollDownPage,
            AppAction::ScrollUpPage,
            AppAction::ScrollToTop,
            AppAction::ScrollToBottom,
            AppAction::JumpToBufferTop,
            AppAction::JumpToBufferBottom,
            AppAction::OpenGotoPrompt,
        ],
    ),
    (
        "Search & Diff",
        &[
            AppAction::Search,
            AppAction::NextMatch,
            AppAction::PrevMatch,
            AppAction::ToggleMatchesPicker,
            AppAction::CrossSlotSearch,
            AppAction::CancelSearch,
            AppAction::CompareSlots,
            AppAction::NextDiff,
            AppAction::PrevDiff,
        ],
    ),
    (
        "Slots, Pins & Views",
        &[
            AppAction::ToggleFuzzyFinder,
            AppAction::ToggleViewMode,
            AppAction::ToggleSlotSwitcher,
            AppAction::NextSlot,
            AppAction::PrevSlot,
            AppAction::CloseSlot,
            AppAction::TogglePinRegion,
            AppAction::TogglePinsPicker,
            AppAction::OpenDeriveModal,
            AppAction::ShowHelpModal,
            AppAction::Quit,
        ],
    ),
];

/// Formats the live help modal lines strictly from `&KeyBindings` (zero hardcoded key strings).
pub fn build_help_modal_lines(theme: &Theme, bindings: &KeyBindings) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let dismiss_key = bindings.get_shortcut_string(AppAction::DismissFinder);
    let help_key = bindings.get_shortcut_string(AppAction::ShowHelpModal);
    let quit_key = bindings.get_shortcut_string(AppAction::Quit);
    let down_key = bindings.get_shortcut_string(AppAction::MoveCursorDown);
    let up_key = bindings.get_shortcut_string(AppAction::MoveCursorUp);
    lines.push(Line::from(Span::styled(
        format!(
            "Live keybindings ({}/{} scroll, {} / {} / {} close)",
            down_key, up_key, dismiss_key, help_key, quit_key
        ),
        theme.style_null.italic(),
    )));

    for (group_name, actions) in HELP_GROUPS {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            (*group_name).to_string(),
            theme.title.bold(),
        )));
        for &action in *actions {
            let key_str = bindings.get_shortcut_string(action);
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:width$} ", key_str, width = layout_consts::HELP_KEY_COL_WIDTH),
                    theme.style_digit.bold(),
                ),
                Span::styled(action.description().to_string(), theme.style_other),
            ]));
        }
    }
    lines
}

/// Renders the `?` Help modal overlay strictly from live `&KeyBindings` with vertical scrolling.
pub fn render_help_modal(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    bindings: &KeyBindings,
    scroll: u16,
) {
    let popup = PickerComponent::centered_rect(
        layout_consts::HELP_MODAL_WIDTH_PCT,
        layout_consts::HELP_MODAL_HEIGHT_PCT,
        area,
    );
    frame.render_widget(Clear, popup);
    let block = Block::bordered()
        .title(" Keybindings & Help ")
        .border_style(theme.title);
    let lines = build_help_modal_lines(theme, bindings);
    let max_scroll = lines
        .len()
        .saturating_sub(popup.height.saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD) as usize)
        .min(u16::MAX as usize) as u16;
    let clamped_scroll = scroll.min(max_scroll);
    let widget = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((clamped_scroll, 0));
    frame.render_widget(widget, popup);
}

/// Renders a centered prompt modal (used for `:` Goto Offset and `gS` Cross-Slot Search).
#[allow(clippy::too_many_arguments)]
pub fn render_prompt_modal(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    bindings: &KeyBindings,
    title: &str,
    hint: &str,
    input: &str,
    error: Option<&str>,
) {
    let horiz = PickerComponent::centered_rect(
        layout_consts::GOTO_MODAL_WIDTH_PCT,
        layout_consts::HELP_MODAL_HEIGHT_PCT,
        area,
    );
    let modal_h = layout_consts::GOTO_MODAL_HEIGHT_LINES.min(area.height.max(1));
    let modal_y =
        area.y + area.height.saturating_sub(modal_h) / layout_consts::CENTER_HALF_DIVISOR;
    let popup = Rect::new(horiz.x, modal_y, horiz.width, modal_h);

    frame.render_widget(Clear, popup);
    let block = Block::bordered()
        .title(format!(" {} ", title))
        .border_style(theme.title);

    let mut lines = Vec::new();
    let input_line = if input.is_empty() {
        Line::from(vec![
            Span::styled("> ", theme.title.bold()),
            Span::styled(hint.to_string(), theme.empty),
        ])
    } else {
        Line::from(vec![
            Span::styled("> ", theme.title.bold()),
            Span::styled(input.to_string(), theme.style_other),
            Span::styled("█", theme.title),
        ])
    };
    lines.push(input_line);

    if let Some(err_msg) = error {
        lines.push(Line::from(Span::styled(
            err_msg.to_string(),
            theme.style_control.bold(),
        )));
    } else {
        let confirm_key = bindings.get_shortcut_string(AppAction::ConfirmSelection);
        let cancel_key = bindings.get_shortcut_string(AppAction::DismissFinder);
        lines.push(Line::from(Span::styled(
            format!("{} to confirm  |  {} to cancel", confirm_key, cancel_key),
            theme.style_null.italic(),
        )));
    }

    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

fn pack_which_key_lines(
    theme: &Theme,
    continuations: &[(String, AppAction)],
    width: usize,
) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut cur_w: usize = 1;
    for (suffix, action) in continuations {
        let key_part = format!("[{}]", suffix);
        let desc_part = format!(" {}  ", action.description());
        let item_w = key_part.width() + desc_part.width();
        if cur_w > 1 && cur_w + item_w > width {
            rows.push(Line::from(std::mem::take(&mut cur_spans)));
            cur_spans.push(Span::raw(" "));
            cur_w = 1;
        }
        cur_spans.push(Span::styled(key_part, theme.style_digit.bold()));
        cur_spans.push(Span::styled(desc_part, theme.style_other));
        cur_w = cur_w.saturating_add(item_w);
    }
    if cur_spans.len() > 1 {
        rows.push(Line::from(cur_spans));
    }
    rows
}

/// Renders the calm `which-key` bottom bar above the footer when a prefix chord is pending,
/// packing intact `[key] description` items across up to `WHICH_KEY_MAX_CONTENT_ROWS` rows.
pub fn render_which_key_bar(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    bindings: &KeyBindings,
    prefix_label: &str,
    continuations: &[(String, AppAction)],
) {
    let min_needed = layout_consts::WHICH_KEY_BAR_HEIGHT + layout_consts::FOOTER_HEIGHT_LINES;
    if area.height < min_needed || continuations.is_empty() {
        return;
    }

    let packed = pack_which_key_lines(theme, continuations, (area.width as usize).max(1));
    let max_content_rows = layout_consts::WHICH_KEY_MAX_CONTENT_ROWS
        .min(area.height.saturating_sub(layout_consts::FOOTER_HEIGHT_LINES + 1).max(1));
    let content_rows = (packed.len().max(1) as u16).min(max_content_rows);
    let bar_height = 1u16.saturating_add(content_rows);

    let bar_y = area
        .bottom()
        .saturating_sub(layout_consts::FOOTER_HEIGHT_LINES + bar_height);
    let bar_area = Rect::new(area.x, bar_y, area.width, bar_height);
    frame.render_widget(Clear, bar_area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(bar_area);

    let cancel_key = bindings.get_shortcut_string(AppAction::DismissFinder);
    let header = Line::from(vec![
        Span::styled(format!(" {} ", prefix_label), theme.title.bold().reversed()),
        Span::styled(
            format!("  pending chord ({} to cancel)", cancel_key),
            theme.style_null.italic(),
        ),
    ]);
    if let Some(&top) = chunks.first() {
        frame.render_widget(Paragraph::new(header), top);
    }
    if let Some(&bottom) = chunks.get(1) {
        frame.render_widget(Paragraph::new(packed), bottom);
    }
}

impl UIApp {
    pub(crate) fn render_overlays(&self, frame: &mut Frame, area: Rect) {
        if self.which_key_visible
            && !self.sequence_accumulator.is_empty()
            && !self.active_modal.is_open()
        {
            let prefix = KeyBindings::format_sequence_label(&self.sequence_accumulator);
            let conts = self
                .config
                .bindings
                .continuations_for_prefix(InputMode::Normal, &self.sequence_accumulator);
            crate::ui_overlays::render_which_key_bar(
                frame,
                area,
                &self.config.theme,
                &self.config.bindings,
                &prefix,
                &conts,
            );
        }

        self.render_active_modal(frame, area);
    }

    fn render_active_modal(&self, frame: &mut Frame, area: Rect) {
        match &self.active_modal {
            ActiveModal::None => {}
            ActiveModal::Help { scroll } => {
                render_help_modal(frame, area, &self.config.theme, &self.config.bindings, *scroll);
            }
            ActiveModal::Goto { input, error } => {
                render_prompt_modal(
                    frame,
                    area,
                    &self.config.theme,
                    &self.config.bindings,
                    "Goto Offset",
                    "0x1000 | 4096 | 4KiB | +64 | -16 | 50%",
                    input,
                    error.as_deref(),
                );
            }
            ActiveModal::CrossSlotSearch { input, error } => {
                render_prompt_modal(
                    frame,
                    area,
                    &self.config.theme,
                    &self.config.bindings,
                    "Cross-Slot Search",
                    "pattern (all open slots)",
                    input,
                    error.as_deref(),
                );
            }
            ActiveModal::Derive { input, error } => {
                let slot_label = self
                    .engine
                    .slots
                    .focus_id()
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "-".to_string());
                crate::ui_transform::render_derive_modal(
                    frame,
                    area,
                    &self.config.theme,
                    &self.config.bindings,
                    &slot_label,
                    self.engine.cursor_offset,
                    input,
                    error.as_deref(),
                );
            }
        }
    }


    pub(crate) fn handle_track4_global_action(
        &mut self,
        action: &AppAction,
        cols: usize,
        signals: &mut Vec<AppSignal>,
    ) {
        match action {
            AppAction::ShowHelpModal => {
                self.active_modal = ActiveModal::Help { scroll: 0 };
                self.ui_dirty = true;
            }
            AppAction::OpenGotoPrompt => {
                if self.engine.active_view().is_some() {
                    self.active_modal = ActiveModal::Goto {
                        input: String::new(),
                        error: None,
                    };
                    self.input_mode = InputMode::Insert;
                    self.ui_dirty = true;
                }
            }
            AppAction::CrossSlotSearch => {
                if !self.engine.slots.is_empty() {
                    self.active_modal = ActiveModal::CrossSlotSearch {
                        input: String::new(),
                        error: None,
                    };
                    self.input_mode = InputMode::Insert;
                    self.ui_dirty = true;
                }
            }
            AppAction::TogglePinRegion => self.toggle_pin_at_cursor(),
            AppAction::TogglePinsPicker => self.toggle_picker_layer(signals, |app| {
                let mut all_pins = Vec::new();
                for meta in app.engine.slots.list_slots() {
                    for pin in meta.pins {
                        all_pins.push((meta.id, pin));
                    }
                }
                PickerComponent::new_pins_picker(
                    all_pins,
                    app.engine.transformer.clone_box(),
                    &app.config.picker,
                )
            }),
            AppAction::CompareSlots => self.trigger_compare_slots(cols),
            AppAction::NextDiff => self.step_diff_jump(true, cols),
            AppAction::PrevDiff => self.step_diff_jump(false, cols),
            AppAction::OpenDeriveModal => self.open_derive_modal(),
            _ => {}
        }
    }

    fn toggle_pin_at_cursor(&mut self) {
        let Some(focus_slot) = self.engine.slots.focus_slot_ref() else {
            return;
        };
        let cursor = self.engine.cursor_offset;
        let file_len = focus_slot.file_size();
        let existing_id = focus_slot
            .pinned_regions
            .iter()
            .find(|p| cursor >= p.offset && cursor < p.offset.saturating_add(p.len as u64))
            .map(|p| p.id);

        let res = if let Some(pid) = existing_id {
            self.engine.slots.unpin_region(None, Some(pid)).map(|_| ())
        } else if file_len == 0 {
            Err(crate::Error::InvalidOperation(
                "Cannot pin an empty file".to_string(),
            ))
        } else {
            let max_rem = file_len.saturating_sub(cursor) as usize;
            let len = max_rem.min(layout_consts::DEFAULT_TUI_PIN_LENGTH).max(1);
            let label = Some(format!("@0x{:x}", cursor));
            self.engine.slots.pin_region(None, cursor, len, label).map(|_| ())
        };
        if let Err(e) = res {
            self.engine
                .set_status(EngineStatus::ErrorBanner(e.to_string()));
        }
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }

    fn trigger_compare_slots(&mut self, cols: usize) {
        let Some(focus_id) = self.engine.slots.focus_id() else {
            return;
        };
        let other_id = self
            .engine
            .slots
            .list_slots()
            .into_iter()
            .find(|m| m.id != focus_id)
            .map(|m| m.id);
        let Some(slot_b) = other_id else {
            self.engine.set_status(EngineStatus::ErrorBanner(
                "Open at least two slots to compare".to_string(),
            ));
            self.ui_dirty = true;
            return;
        };
        let rows = self
            .cached_layout
            .as_ref()
            .map(|l| l.rows)
            .unwrap_or(layout_consts::DEFAULT_LAYOUT_ROWS);
        let budget = crate::diff_stream::DiffBudget {
            max_diffs: layout_consts::TUI_DIFF_MAX_RUNS,
            ..crate::diff_stream::DiffBudget::default()
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        match self.engine.compare_slots(
            focus_id, 0, None, slot_b, 0, None, budget, &cancel, None,
        ) {
            Ok(res) if !res.diffs.is_empty() => {
                let first_off = res.diffs[0].offset_a;
                if let Err(e) = self.engine.handle_signal(
                    crate::engine::EngineSignal::JumpToOffset(first_off),
                    cols,
                    rows,
                ) {
                    self.engine.set_status(EngineStatus::ErrorBanner(e.to_string()));
                } else {
                    self.sync_active_slot_layer();
                    self.sync_hex_cursor(cols);
                }
            }
            Ok(_) => {}
            Err(e) => {
                self.engine.set_status(EngineStatus::ErrorBanner(e.to_string()));
            }
        }
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }

    fn step_diff_jump(&mut self, forward: bool, cols: usize) {
        let rows = self
            .cached_layout
            .as_ref()
            .map(|l| l.rows)
            .unwrap_or(layout_consts::DEFAULT_LAYOUT_ROWS);
        match self.engine.jump_diff(forward, cols, rows) {
            Ok(Some(_)) => {
                self.sync_active_slot_layer();
                self.sync_hex_cursor(cols);
            }
            Ok(None) => {}
            Err(e) => {
                self.engine.set_status(EngineStatus::ErrorBanner(e.to_string()));
            }
        }
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }

    pub(crate) fn handle_active_modal_action(
        &mut self,
        action: &AppAction,
        cols: usize,
        rows: usize,
    ) -> crate::Result<bool> {
        match &mut self.active_modal {
            ActiveModal::None => Ok(false),
            ActiveModal::Help { scroll } => {
                match action {
                    AppAction::Quit
                    | AppAction::DismissFinder
                    | AppAction::ShowHelpModal
                    | AppAction::CancelSearch => {
                        self.active_modal = ActiveModal::None;
                        self.ui_dirty = true;
                    }
                    AppAction::MoveCursorDown => {
                        *scroll = scroll.saturating_add(1);
                        self.ui_dirty = true;
                    }
                    AppAction::MoveCursorUp => {
                        *scroll = scroll.saturating_sub(1);
                        self.ui_dirty = true;
                    }
                    AppAction::ScrollDownPage => {
                        *scroll = scroll.saturating_add(layout_consts::HELP_MODAL_PAGE_STEP);
                        self.ui_dirty = true;
                    }
                    AppAction::ScrollUpPage => {
                        *scroll = scroll.saturating_sub(layout_consts::HELP_MODAL_PAGE_STEP);
                        self.ui_dirty = true;
                    }
                    AppAction::ScrollToTop => {
                        *scroll = 0;
                        self.ui_dirty = true;
                    }
                    _ => {}
                }
                Ok(true)
            }
            ActiveModal::Goto { .. } => self.handle_goto_modal_action(action, cols, rows),
            ActiveModal::CrossSlotSearch { .. } => self.handle_cross_slot_modal_action(action, cols),
            ActiveModal::Derive { .. } => Ok(self.handle_derive_modal_action(*action)),
        }
    }

    fn handle_goto_modal_action(
        &mut self,
        action: &AppAction,
        cols: usize,
        rows: usize,
    ) -> crate::Result<bool> {
        match action {
            AppAction::TypeChar(c) => {
                if let crate::ui_overlays::ActiveModal::Goto { input, error } = &mut self.active_modal {
                    input.push(*c);
                    *error = None;
                }
            }
            AppAction::Backspace => {
                if let crate::ui_overlays::ActiveModal::Goto { input, error } = &mut self.active_modal {
                    input.pop();
                    *error = None;
                }
            }
            AppAction::DismissFinder | AppAction::CancelSearch => {
                self.active_modal = crate::ui_overlays::ActiveModal::None;
                self.input_mode = InputMode::Normal;
            }
            AppAction::ConfirmSelection => {
                let raw = match &self.active_modal {
                    crate::ui_overlays::ActiveModal::Goto { input, .. } => input.clone(),
                    _ => String::new(),
                };
                let file_size = self
                    .engine
                    .active_view()
                    .and_then(|fv| fv.file_size().ok())
                    .unwrap_or(0);
                match crate::ui_overlays::parse_goto_offset_input(
                    &raw,
                    self.engine.cursor_offset,
                    file_size,
                ) {
                    Ok(target) => {
                        self.active_modal = crate::ui_overlays::ActiveModal::None;
                        self.input_mode = InputMode::Normal;
                        self.handle_signal(AppSignal::JumpToOffset(target), cols, rows)?;
                    }
                    Err(msg) => {
                        if let crate::ui_overlays::ActiveModal::Goto { error, .. } = &mut self.active_modal {
                            *error = Some(msg);
                        }
                    }
                }
            }
            _ => {}
        }
        self.ui_dirty = true;
        Ok(true)
    }

    fn handle_cross_slot_modal_action(
        &mut self,
        action: &AppAction,
        cols: usize,
    ) -> crate::Result<bool> {
        match action {
            AppAction::TypeChar(c) => {
                if let crate::ui_overlays::ActiveModal::CrossSlotSearch { input, error } = &mut self.active_modal {
                    input.push(*c);
                    *error = None;
                }
            }
            AppAction::Backspace => {
                if let crate::ui_overlays::ActiveModal::CrossSlotSearch { input, error } = &mut self.active_modal {
                    input.pop();
                    *error = None;
                }
            }
            AppAction::DismissFinder | AppAction::CancelSearch => {
                self.active_modal = crate::ui_overlays::ActiveModal::None;
                self.input_mode = InputMode::Normal;
            }
            AppAction::ConfirmSelection => {
                let raw = match &self.active_modal {
                    crate::ui_overlays::ActiveModal::CrossSlotSearch { input, .. } => input.trim().to_string(),
                    _ => String::new(),
                };
                if raw.is_empty() {
                    if let crate::ui_overlays::ActiveModal::CrossSlotSearch { error, .. } = &mut self.active_modal {
                        *error = Some("Enter a search pattern".to_string());
                    }
                } else {
                    self.execute_cross_slot_search_modal(raw, cols);
                }
            }
            _ => {}
        }
        self.ui_dirty = true;
        Ok(true)
    }

    fn execute_cross_slot_search_modal(&mut self, query: String, cols: usize) {
        let budget = crate::search_stream::SearchBudget {
            max_matches: layout_consts::TUI_CROSS_SLOT_MAX_MATCHES,
            ..crate::search_stream::SearchBudget::default()
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        match self.engine.stream_search_slots(
            crate::cross_slot::SearchScope::AllSlots,
            &query,
            crate::search::SearchQueryOptions::default(),
            None,
            None,
            crate::search_stream::SearchDirection::Forward,
            budget,
            &cancel,
            None,
        ) {
            Ok(res) => {
                self.active_modal = crate::ui_overlays::ActiveModal::None;
                self.input_mode = InputMode::Normal;
                let mut picker = crate::picker::PickerComponent::new_cross_slot_matches(
                    res.matches,
                    query,
                    self.engine.transformer.clone_box(),
                    &self.config.picker,
                )
                .with_workspace_boundary(
                    self.engine.workspace_root.clone(),
                    self.engine.enforce_workspace_boundary,
                );
                picker.update_preview(cols);
                self.layers.push(AppLayer::FuzzyFinder(Box::new(picker)));
                self.engine.is_dirty = true;
            }
            Err(e) => {
                if let crate::ui_overlays::ActiveModal::CrossSlotSearch { error, .. } = &mut self.active_modal {
                    *error = Some(e.to_string());
                }
            }
        }
    }

    pub(crate) fn reset_search_prompt_history(&mut self) {
        self.search_history_cursor = None;
        self.search_history_draft.clear();
    }

    pub(crate) fn open_search_prompt(&mut self) {
        if self.engine.active_view().is_none() {
            return;
        }
        if matches!(self.engine.status(), EngineStatus::ErrorBanner(_)) {
            self.engine.set_status(EngineStatus::Ready);
        }
        self.reset_search_prompt_history();
        self.footer_state = crate::ui::FooterState::SearchPrompt;
        self.search_input.clear();
        self.input_mode = InputMode::Insert;
        self.engine.is_dirty = true;
    }

    pub(crate) fn close_search_prompt_on_slot_change(&mut self) {
        self.reset_search_prompt_history();
        if matches!(
            self.footer_state,
            crate::ui::FooterState::SearchPrompt
                | crate::ui::FooterState::BackgroundSearch
                | crate::ui::FooterState::CancelSearchPrompt
        ) {
            self.footer_state = crate::ui::FooterState::Normal;
            self.input_mode = InputMode::Normal;
            self.search_input.clear();
        }
    }

    pub(crate) fn grep_load_more_offset(&self, forward: bool) -> u64 {
        let fallback = self.engine.cursor_offset;
        if forward {
            self.engine
                .grep_state
                .matches
                .last()
                .map(|m| m.end)
                .unwrap_or(fallback)
        } else {
            self.engine
                .grep_state
                .matches
                .first()
                .map(|m| m.start)
                .unwrap_or(fallback)
        }
    }

    pub(crate) fn clear_active_search(&mut self) {
        self.engine.cancel_and_join_search();
        self.engine.grep_state.matches.clear();
        self.engine.grep_state.active_match_index = None;
        self.engine.grep_state.query.clear();
        self.engine.grep_state.error = None;
        self.engine.grep_state.has_more_forward = false;
        self.engine.grep_state.has_more_backward = false;
        self.footer_state = crate::ui::FooterState::Normal;
        self.engine.is_dirty = true;
    }

    pub(crate) fn cycle_search_prompt_history(&mut self, older: bool) {
        let queries = self.engine.grep_state.history.distinct_recent_queries();
        if queries.is_empty() {
            if !older && self.search_history_cursor.is_some() {
                self.search_history_cursor = None;
                self.search_input = std::mem::take(&mut self.search_history_draft);
                self.engine.is_dirty = true;
                self.ui_dirty = true;
            }
            return;
        }
        if older {
            let next = match self.search_history_cursor {
                None => {
                    self.search_history_draft = self.search_input.clone();
                    0
                }
                Some(idx) => idx.saturating_add(1).min(queries.len().saturating_sub(1)),
            };
            self.search_history_cursor = Some(next);
            self.search_input = queries[next].to_string();
        } else {
            match self.search_history_cursor {
                None => return,
                Some(0) => {
                    self.search_history_cursor = None;
                    self.search_input = std::mem::take(&mut self.search_history_draft);
                }
                Some(idx) => {
                    let next = idx.saturating_sub(1).min(queries.len().saturating_sub(1));
                    self.search_history_cursor = Some(next);
                    self.search_input = queries[next].to_string();
                }
            }
        }
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }
}
