//! TUI Live Data Inspector bottom dock renderer, adaptive layout math, and `UIApp` helpers.
//!
//! Renders simultaneous Little-Endian and Big-Endian scalar decodes from a stack-allocated
//! [`DataInspectorSnapshot`] across responsive height (`Full` / `Compact` / `Suppressed`)
//! and width (`Wide` / `Standard 80-col` / `Narrow`) breakpoints with zero border overflow.

use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::symbols::border;
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Widget};

use crate::config::{layout_consts, AppAction, KeyBindings, Theme};
use crate::engine::CompareState;
use crate::inspector::{
    inspect_focus_slot, write_f32, write_f64, write_utf8_safe, DataInspectorSnapshot, PeerDiffInfo,
    INSPECTOR_WINDOW_BYTES,
};
use crate::buffered_file::ViewTransformer;
use crate::ui::{compute_pane_constraints_for_width, render_pane_line, AppLayer, UIApp, ViewportLayout};

/// Full bottom dock height (2 borders + 6 scalar rows) for terminals with `height >= 16`.
pub const INSPECTOR_FULL_HEIGHT: u16 = 8;
/// Compact bottom dock height (2 borders + 2 summary rows) for `11 <= height < 16`.
pub const INSPECTOR_COMPACT_HEIGHT: u16 = 4;
/// Minimum terminal height required to display the full 8-line dock.
pub const INSPECTOR_FULL_MIN_TERM_HEIGHT: u16 = 16;
/// Minimum terminal height required to display the compact 4-line dock.
pub const INSPECTOR_COMPACT_MIN_TERM_HEIGHT: u16 = 11;
/// Footer width threshold below which `[?] Help` is omitted when diff/search badges are active.
pub const WIDE_FOOTER_HELP_THRESHOLD: usize = 115;

const MIN_RENDER_HEIGHT: u16 = INSPECTOR_COMPACT_HEIGHT;
const MIN_RENDER_WIDTH: u16 = 4;
const WIDE_INNER_WIDTH: usize = 104;
const STANDARD_INNER_WIDTH: usize = 78;
const DECIMAL_OFFSET_MIN_WIDTH: usize = 56;
const NIBBLE_SPLIT_SHIFT: u8 = 4;
const LOW_NIBBLE_MASK: u8 = 0x0F;
const RAW_GROUP_HALF: usize = 4;
const ROW_CAP: usize = 160;
const ROW_IDX_0: u16 = 0;
const ROW_IDX_1: u16 = 1;
const ROW_IDX_2: u16 = 2;
const ROW_IDX_3: u16 = 3;
const ROW_IDX_4: u16 = 4;
const ROW_IDX_5: u16 = 5;
const FULL_CONTENT_ROWS: u16 = 6;
const COMPACT_CONTENT_ROWS: u16 = 2;

/// Computes the adaptive height of the Live Data Inspector bottom dock for `term_height`.
#[inline]
pub const fn inspector_dock_height(term_height: u16, visible: bool) -> u16 {
    if !visible {
        return 0;
    }
    if term_height >= INSPECTOR_FULL_MIN_TERM_HEIGHT {
        INSPECTOR_FULL_HEIGHT
    } else if term_height >= INSPECTOR_COMPACT_MIN_TERM_HEIGHT {
        INSPECTOR_COMPACT_HEIGHT
    } else {
        0
    }
}

/// Renders the Live Data Inspector bottom dock for the active Focus Slot into `buf`.
pub fn render_inspector_dock(
    buf: &mut Buffer,
    rect: Rect,
    engine: &crate::engine::FileEngine,
    theme: &Theme,
    bindings: &KeyBindings,
) {
    if rect.height < MIN_RENDER_HEIGHT || rect.width < MIN_RENDER_WIDTH {
        return;
    }
    let Some(snap) = inspect_focus_slot(engine) else {
        return;
    };

    let inner_w = rect.width.saturating_sub(2) as usize;
    let toggle_key = bindings.get_shortcut_string(AppAction::ToggleDataInspector);
    let title = format_dock_title(&snap, inner_w, &toggle_key);

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_set(border::THICK)
        .border_style(theme.title);

    let inner = block.inner(rect);
    block.render(rect, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if snap.read_error {
        render_single_message(buf, inner, " [Read error inspecting cursor bytes]", theme.style_control);
        return;
    }
    if snap.len == 0 {
        let msg = if snap.file_size == 0 {
            " (empty file — no bytes at cursor)"
        } else {
            " (EOF — 0 bytes remaining at cursor)"
        };
        render_single_message(buf, inner, msg, theme.style_null);
        return;
    }

    if inner.height >= FULL_CONTENT_ROWS {
        render_full_rows(buf, inner, &snap, theme);
    } else if inner.height >= COMPACT_CONTENT_ROWS {
        render_compact_rows(buf, inner, &snap, theme);
    }
}

fn render_single_message(buf: &mut Buffer, inner: Rect, text: &str, style: ratatui::style::Style) {
    let spans = [Span::styled(text, style)];
    render_pane_line(buf, inner.y, inner.x, inner.width, &spans);
}

fn draw_text_row(
    buf: &mut Buffer,
    inner: Rect,
    row_idx: u16,
    text: &str,
    style: ratatui::style::Style,
) {
    if row_idx >= inner.height {
        return;
    }
    let spans = [Span::styled(text, style)];
    render_pane_line(buf, inner.y + row_idx, inner.x, inner.width, &spans);
}

fn format_dock_title(snap: &DataInspectorSnapshot, inner_w: usize, toggle_key: &str) -> String {
    let mut suffix = String::with_capacity(ROW_CAP);
    if snap.read_error {
        suffix.push_str(" [ERR]");
    } else if snap.file_size > 0 && (snap.len as usize) < INSPECTOR_WINDOW_BYTES {
        let _ = write!(suffix, " [EOF {}/{}B]", snap.len, INSPECTOR_WINDOW_BYTES);
    }
    if let Some(peer) = snap.peer_diff {
        append_peer_diff_tag(&mut suffix, snap.u8_val(), peer);
    }
    if inner_w >= WIDE_INNER_WIDTH {
        let _ = write!(suffix, " [{}: hide] ", toggle_key);
    } else {
        let _ = write!(suffix, " [{}] ", toggle_key);
    }

    let mut out = String::with_capacity(ROW_CAP);
    if inner_w >= WIDE_INNER_WIDTH {
        let _ = write!(out, " Data Inspector @ 0x{:08x} ({})", snap.offset, snap.offset);
    } else if inner_w >= DECIMAL_OFFSET_MIN_WIDTH {
        let _ = write!(out, " Insp @ 0x{:08x} ({})", snap.offset, snap.offset);
        if out.chars().count() + suffix.chars().count() > inner_w {
            out.clear();
            let _ = write!(out, " Insp @ 0x{:08x}", snap.offset);
        }
    } else {
        let _ = write!(out, " Insp @ 0x{:x}", snap.offset);
    }
    out.push_str(&suffix);
    out
}

fn append_peer_diff_tag(out: &mut String, cur_byte: Option<u8>, peer: PeerDiffInfo) {
    if peer.is_tail {
        let _ = write!(out, " │ Tail +{}", peer.focus_slot);
        return;
    }
    let same_slot_off = (peer.focus_slot == peer.peer_slot).then_some(peer.peer_offset).flatten();
    match (cur_byte, peer.peer_byte, same_slot_off) {
        (Some(a), Some(b), Some(poff)) => {
            let _ = write!(
                out,
                " │ {}:{:02x}!={}:{:02x}@0x{:x}",
                peer.focus_slot, a, peer.peer_slot, b, poff
            );
        }
        (Some(a), Some(b), None) => {
            let _ = write!(out, " │ {}:{:02x}!={}:{:02x}", peer.focus_slot, a, peer.peer_slot, b);
        }
        (Some(a), None, Some(poff)) => {
            let _ = write!(
                out,
                " │ {}:{:02x} vs {}:??@0x{:x}",
                peer.focus_slot, a, peer.peer_slot, poff
            );
        }
        (Some(a), None, None) => {
            let _ = write!(out, " │ {}:{:02x} vs {}:??", peer.focus_slot, a, peer.peer_slot);
        }
        (None, _, _) => {}
    }
}

fn push_raw_bytes(out: &mut String, bytes: &[u8]) {
    for (idx, b) in bytes.iter().enumerate() {
        if idx == RAW_GROUP_HALF {
            out.push(' ');
        }
        let _ = write!(out, "{:02x}", b);
    }
}

fn push_nibble_bits(out: &mut String, byte: u8) {
    let hi = byte >> NIBBLE_SPLIT_SHIFT;
    let lo = byte & LOW_NIBBLE_MASK;
    let _ = write!(out, "{:04b} {:04b}", hi, lo);
}

fn render_full_rows(buf: &mut Buffer, inner: Rect, snap: &DataInspectorSnapshot, theme: &Theme) {
    let w = inner.width as usize;
    let wide = w >= WIDE_INNER_WIDTH;
    let standard = w >= STANDARD_INNER_WIDTH;
    let mut line = String::with_capacity(ROW_CAP);

    build_row_raw_utf8(&mut line, snap, wide, standard);
    draw_text_row(buf, inner, ROW_IDX_0, &line, theme.style_printable);

    build_row_16(&mut line, snap, standard);
    draw_text_row(buf, inner, ROW_IDX_1, &line, theme.style_digit);

    build_row_32(&mut line, snap, wide, standard);
    draw_text_row(buf, inner, ROW_IDX_2, &line, theme.style_digit);

    build_row_u64(&mut line, snap, wide, standard);
    draw_text_row(buf, inner, ROW_IDX_3, &line, theme.style_other);

    build_row_i64(&mut line, snap, standard);
    draw_text_row(buf, inner, ROW_IDX_4, &line, theme.style_other);

    build_row_floats(&mut line, snap, wide, standard);
    draw_text_row(buf, inner, ROW_IDX_5, &line, theme.style_control);
}

fn build_row_raw_utf8(out: &mut String, snap: &DataInspectorSnapshot, wide: bool, standard: bool) {
    out.clear();
    if standard {
        out.push_str("Raw: ");
        push_raw_bytes(out, snap.valid_bytes());
        out.push_str(" │ Bin: ");
        if let Some(b) = snap.u8_val() {
            push_nibble_bits(out, b);
            let _ = write!(out, " │ u8/i8: {}/{}", b, b as i8);
        }
        out.push_str(" │ UTF8: ");
        let _ = write_utf8_safe(out, snap.utf8(), wide);
    } else {
        if let Some(b) = snap.u8_val() {
            let _ = write!(out, "u8/i8:{}/{} │ ", b, b as i8);
            push_nibble_bits(out, b);
            out.push_str(" │ ");
        }
        let _ = write_utf8_safe(out, snap.utf8(), false);
    }
}

fn build_row_16(out: &mut String, snap: &DataInspectorSnapshot, standard: bool) {
    out.clear();
    match (snap.u16_le(), snap.u16_be(), snap.i16_le(), snap.i16_be()) {
        (Some(ul), Some(ub), Some(il), Some(ib)) if standard => {
            let _ = write!(
                out,
                "u16 L:{:<5} ({:04x}) B:{:<5} ({:04x}) │ i16 L:{:<6} B:{:<6}",
                ul, ul, ub, ub, il, ib
            );
        }
        (Some(ul), Some(ub), Some(il), Some(ib)) => {
            let _ = write!(out, "u16 L:{} B:{} │ i16 L:{} B:{}", ul, ub, il, ib);
        }
        _ => out.push_str("u16 L:— B:— │ i16 L:— B:—"),
    }
}

fn build_row_32(out: &mut String, snap: &DataInspectorSnapshot, wide: bool, standard: bool) {
    out.clear();
    match (snap.u32_le(), snap.u32_be(), snap.i32_le(), snap.i32_be()) {
        (Some(ul), Some(ub), Some(il), Some(ib)) if wide => {
            let _ = write!(
                out,
                "u32 L:{:<10} (0x{:08x}) B:{:<10} (0x{:08x}) │ i32 L:{:<11} B:{:<11}",
                ul, ul, ub, ub, il, ib
            );
        }
        (Some(ul), Some(ub), Some(il), Some(ib)) if standard => {
            let _ = write!(
                out,
                "u32 L:{:<10} B:{:<10} │ i32 L:{:<11} B:{:<11}",
                ul, ub, il, ib
            );
        }
        (Some(ul), Some(ub), Some(il), Some(ib)) => {
            let _ = write!(out, "u32 L:{} B:{} │ i32 L:{} B:{}", ul, ub, il, ib);
        }
        _ => out.push_str("u32 L:— B:— │ i32 L:— B:—"),
    }
}

fn build_row_u64(out: &mut String, snap: &DataInspectorSnapshot, wide: bool, standard: bool) {
    out.clear();
    match (snap.u64_le(), snap.u64_be()) {
        (Some(ul), Some(ub)) if wide => {
            let _ = write!(
                out,
                "u64 L:{:<20} (0x{:016x}) │ u64 B:{:<20} (0x{:016x})",
                ul, ul, ub, ub
            );
        }
        (Some(ul), Some(ub)) if standard => {
            let _ = write!(out, "u64 L:{:<20} │ u64 B:{:<20}", ul, ub);
        }
        (Some(ul), Some(ub)) => {
            let _ = write!(out, "u64 L:0x{:016x} │ B:0x{:016x}", ul, ub);
        }
        _ => out.push_str("u64 L:— │ u64 B:—"),
    }
}

fn build_row_i64(out: &mut String, snap: &DataInspectorSnapshot, standard: bool) {
    out.clear();
    match (snap.i64_le(), snap.i64_be()) {
        (Some(il), Some(ib)) if standard => {
            let _ = write!(out, "i64 L:{:<20} │ i64 B:{:<20}", il, ib);
        }
        (Some(il), Some(ib)) => {
            let _ = write!(out, "i64 L:{} │ B:{}", il, ib);
        }
        _ => out.push_str("i64 L:— │ i64 B:—"),
    }
}

fn build_row_floats(out: &mut String, snap: &DataInspectorSnapshot, wide: bool, standard: bool) {
    out.clear();
    out.push_str("f32 L:");
    push_opt_f32(out, snap.f32_le(), wide);
    out.push_str(" B:");
    push_opt_f32(out, snap.f32_be(), wide);
    let _ = standard;
    out.push_str(" │ f64 L:");
    push_opt_f64(out, snap.f64_le(), wide);
    out.push_str(" B:");
    push_opt_f64(out, snap.f64_be(), wide);
}

fn push_opt_f32(out: &mut String, val: Option<f32>, wide: bool) {
    match val {
        Some(v) => {
            let _ = write_f32(out, v, wide);
        }
        None => out.push('—'),
    }
}

fn push_opt_f64(out: &mut String, val: Option<f64>, wide: bool) {
    match val {
        Some(v) => {
            let _ = write_f64(out, v, wide);
        }
        None => out.push('—'),
    }
}

fn render_compact_rows(buf: &mut Buffer, inner: Rect, snap: &DataInspectorSnapshot, theme: &Theme) {
    let mut row0 = String::with_capacity(ROW_CAP);
    if let Some(b) = snap.u8_val() {
        let _ = write!(row0, "u8/i8:{}/{} │ ", b, b as i8);
        push_nibble_bits(&mut row0, b);
        row0.push_str(" │ ");
    }
    let _ = write_utf8_safe(&mut row0, snap.utf8(), false);
    row0.push_str(" │ ");
    push_raw_bytes(&mut row0, snap.valid_bytes());
    draw_text_row(buf, inner, ROW_IDX_0, &row0, theme.style_printable);

    let mut row1 = String::with_capacity(ROW_CAP);
    match (snap.u16_le(), snap.u16_be()) {
        (Some(l), Some(b)) => {
            let _ = write!(row1, "u16:{}/{}", l, b);
        }
        _ => row1.push_str("u16:—"),
    }
    row1.push_str(" │ ");
    match (snap.u32_le(), snap.u32_be()) {
        (Some(l), Some(b)) => {
            let _ = write!(row1, "u32:{:08x}/{:08x}", l, b);
        }
        _ => row1.push_str("u32:—"),
    }
    row1.push_str(" │ ");
    match snap.u64_le() {
        Some(l) => {
            let _ = write!(row1, "u64L:{:016x}", l);
        }
        None => row1.push_str("u64L:—"),
    }
    draw_text_row(buf, inner, ROW_IDX_1, &row1, theme.style_digit);
}

/// Appends compare status and tiny-terminal inspector badge into the footer left subtitle.
pub fn append_footer_compare_and_inspector(
    left_sub: &mut String,
    compare_state: Option<&CompareState>,
    inspector_visible: bool,
    inspector_suppressed: bool,
) {
    if let Some(cs) = compare_state {
        if !cs.diffs.is_empty() {
            let di = cs
                .active_diff_index
                .map(|i| i + 1)
                .unwrap_or(layout_consts::FIRST_MATCH_INDEX);
            let plus = if cs.done { "" } else { "+" };
            let _ = write!(left_sub, "Diff [{}/{}{}] │ ", di, cs.diffs.len(), plus);
        } else if !cs.done {
            left_sub.push_str("Diff [partial] │ ");
        } else if cs.tail_a_bytes > 0 || cs.tail_b_bytes > 0 {
            left_sub.push_str("Diff [tail] │ ");
        } else if cs.equal {
            left_sub.push_str("Diff [equal] │ ");
        }
    }
    if inspector_visible && inspector_suppressed {
        let _ = write!(left_sub, "[Insp:h>={}] │ ", INSPECTOR_COMPACT_MIN_TERM_HEIGHT);
    }
}

impl UIApp {
    /// Returns the currently laid-out inspector dock rectangle, if visible and fitting.
    pub fn inspector_area(&self) -> Option<Rect> {
        self.cached_layout.as_ref().and_then(|l| l.inspector_area)
    }

    /// Single source of truth for computing `ViewportLayout` with current `inspector_visible`.
    pub(crate) fn compute_layout(&self, area: Rect) -> ViewportLayout {
        ViewportLayout::compute_with_inspector(
            area,
            self.engine.transformer.as_ref(),
            self.inspector_visible,
        )
    }

    /// Toggles the Live Data Inspector bottom dock when viewing an open file/slot.
    pub(crate) fn toggle_data_inspector(&mut self) {
        if self.engine.active_view().is_none()
            || !matches!(self.layers.last(), Some(AppLayer::View(_)))
        {
            return;
        }
        self.inspector_visible = !self.inspector_visible;
        self.cached_layout = self.last_area.map(|area| self.compute_layout(area));
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }

    pub(crate) fn apply_compare_slots_outcome(
        &mut self,
        cmp: crate::Result<crate::diff_stream::StreamDiffResult>,
        cols: usize,
        rows: usize,
    ) {
        use crate::engine::EngineStatus;
        match cmp {
            Ok(res) if !res.diffs.is_empty() => {
                let first_off = res.diffs[0].offset_a;
                if let Err(e) = self.engine.handle_signal(
                    crate::engine::EngineSignal::JumpToOffset(first_off),
                    cols,
                    rows,
                ) {
                    self.engine.set_status(EngineStatus::ErrorBanner(e.to_string()));
                } else {
                    self.clear_error_banner_if_active();
                    self.sync_hex_cursor(cols);
                }
            }
            Ok(res) if res.done && (res.tail_a_bytes > 0 || res.tail_b_bytes > 0) => {
                self.clear_error_banner_if_active();
                self.step_diff_jump(true, cols);
            }
            Ok(_) => self.clear_error_banner_if_active(),
            Err(e) => self.engine.set_status(EngineStatus::ErrorBanner(e.to_string())),
        }
        self.engine.is_dirty = true;
        self.ui_dirty = true;
    }

    pub(crate) fn clear_error_banner_if_active(&mut self) {
        if matches!(self.engine.status(), crate::engine::EngineStatus::ErrorBanner(_)) {
            self.engine.set_status(crate::engine::EngineStatus::Ready);
        }
    }

    pub(crate) fn clear_active_search(&mut self) {
        let has_search = self.engine.grep_state.is_searching
            || !self.engine.grep_state.matches.is_empty()
            || !self.engine.grep_state.query.is_empty()
            || self.engine.grep_state.error.is_some();
        if has_search {
            let had_search_error = self.engine.grep_state.error.is_some();
            self.engine.cancel_and_join_search();
            self.engine.grep_state.matches.clear();
            self.engine.grep_state.active_match_index = None;
            self.engine.grep_state.query.clear();
            self.engine.grep_state.error = None;
            self.engine.grep_state.has_more_forward = false;
            self.engine.grep_state.has_more_backward = false;
            if had_search_error {
                self.clear_error_banner_if_active();
            }
            self.footer_state = crate::ui::FooterState::Normal;
            self.engine.is_dirty = true;
        } else if self.engine.compare_state.is_some() {
            self.engine.clear_compare_state();
        } else if matches!(self.engine.status(), crate::engine::EngineStatus::ErrorBanner(_)) {
            self.engine.set_status(crate::engine::EngineStatus::Ready);
            self.engine.is_dirty = true;
        }
        self.ui_dirty = true;
    }
}

impl ViewportLayout {
    /// Computes the viewport layout, optionally reserving an adaptive bottom dock
    /// for the Live Data Inspector when `show_inspector` is true and terminal height allows.
    pub fn compute_with_inspector(
        area: Rect,
        transformer: &dyn ViewTransformer,
        show_inspector: bool,
    ) -> Self {
        let dock_h = inspector_dock_height(area.height, show_inspector);
        let (header, data_area, inspector_area, footer) = if dock_h > 0 {
            let [h, d, insp, f] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(layout_consts::HEADER_HEIGHT_LINES),
                    Constraint::Min(1),
                    Constraint::Length(dock_h),
                    Constraint::Length(layout_consts::FOOTER_HEIGHT_LINES),
                ])
                .areas(area);
            (h, d, Some(insp), f)
        } else {
            let [h, d, f] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(layout_consts::HEADER_HEIGHT_LINES),
                    Constraint::Min(1),
                    Constraint::Length(layout_consts::FOOTER_HEIGHT_LINES),
                ])
                .areas(area);
            (h, d, None, f)
        };

        let rows = (data_area.height as usize)
            .saturating_sub(layout_consts::BLOCK_VERTICAL_OVERHEAD as usize);
        let cols = if data_area.width > 0 {
            transformer.calculate_cols(data_area.width as usize).max(1)
        } else {
            0
        };
        let constraints =
            compute_pane_constraints_for_width(transformer, cols, data_area.width as usize);
        let data_panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(data_area)
            .to_vec();

        Self {
            header,
            data_area,
            data_panes,
            inspector_area,
            footer,
            cols,
            rows,
        }
    }
}

/// Truncates `text` to at most `max_cols` terminal display columns without splitting UTF-8.
pub fn truncate_str_to_width(text: &str, max_cols: usize) -> &str {
    use unicode_width::UnicodeWidthChar;
    if max_cols == 0 {
        return "";
    }
    let mut used = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > max_cols {
            return &text[..byte_idx];
        }
        used += w;
    }
    text
}
