//! Compile-time zero-`serde_json::Value` Pure-TOON v4.4 DTOs for all core MCP tools.
//!
//! Every core MCP response implements [`ToonEncode`] + [`serde::Serialize`]. On the
//! default Pure-TOON path (`--structured-content` off), [`encode_dto_toon`] streams
//! directly into the server's reusable `toon_buf` without ever constructing an
//! intermediate `serde_json::Value` tree.

use serde::Serialize;

use crate::mcp_schemas::format_mcp_tool_result;
use crate::toon::{shrink_toon_scratch_if_oversized, ToonWriter};

/// Trait implemented by strongly-typed MCP response DTOs to stream Pure-TOON v4.4
/// directly into a [`ToonWriter`] with zero intermediate JSON allocations.
pub trait ToonEncode {
    fn encode_toon(&self, w: &mut ToonWriter<'_>);
}

/// Encodes any typed MCP DTO directly into Pure-TOON v4.4 text.
/// Only serializes `structuredContent` JSON when `include_structured == true`.
pub(crate) fn encode_dto_toon<T: ToonEncode + Serialize>(
    dto: &T,
    toon_buf: &mut String,
    include_structured: bool,
) -> serde_json::Value {
    toon_buf.clear();
    {
        let mut writer = ToonWriter::new(toon_buf);
        dto.encode_toon(&mut writer);
    }
    let text = toon_buf.trim_end_matches('\n').to_string();
    shrink_toon_scratch_if_oversized(toon_buf);
    let structured = if include_structured {
        serde_json::to_value(dto).ok()
    } else {
        None
    };
    format_mcp_tool_result(text, structured, include_structured)
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewEntryDto {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewsListDto {
    pub views: Vec<ViewEntryDto>,
}

impl ToonEncode for ViewsListDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        if self.views.is_empty() {
            w.write_empty_array_field("views");
            return;
        }
        w.write_table_header("views", self.views.len(), &["id", "name", "description"]);
        for v in &self.views {
            w.push_raw("  ");
            w.write_cell_str(&v.id);
            w.push_char('\t');
            w.write_cell_str(&v.name);
            w.push_char('\t');
            w.write_cell_str(&v.description);
            w.push_char('\n');
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetViewModeDto {
    pub status: &'static str,
    pub slot_id: Option<String>,
    pub view_id: String,
    pub active_view_tools: Vec<String>,
}

impl ToonEncode for SetViewModeDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_opt_str("slot_id", self.slot_id.as_deref());
        w.write_field_str("view_id", &self.view_id);
        w.write_str_array_field("active_view_tools", &self.active_view_tools);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenFileDto {
    pub status: &'static str,
    pub slot_id: String,
    pub reused: bool,
    pub focused: bool,
    pub backing: String,
    pub file_path: String,
    pub file_size: u64,
    pub cursor_offset: u64,
    pub view_id: String,
    pub active_view: String,
    pub stale: bool,
    pub evicted_slots: Vec<String>,
    pub engine_status: String,
}

impl ToonEncode for OpenFileDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_bool("reused", self.reused);
        w.write_field_bool("focused", self.focused);
        w.write_field_str("backing", &self.backing);
        w.write_field_str("file_path", &self.file_path);
        w.write_field_u64("file_size", self.file_size);
        w.write_field_u64("cursor_offset", self.cursor_offset);
        w.write_field_str("view_id", &self.view_id);
        w.write_field_str("active_view", &self.active_view);
        w.write_field_bool("stale", self.stale);
        w.write_str_array_field("evicted_slots", &self.evicted_slots);
        w.write_field_str("engine_status", &self.engine_status);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PinDto {
    pub pin_id: String,
    pub offset: u64,
    pub len: usize,
    pub label: Option<String>,
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OriginDto {
    pub producer: String,
    pub source_slot: Option<String>,
    pub source_start: Option<u64>,
    pub source_end: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SlotSearchHistoryRowDto {
    pub seq: u64,
    pub query: String,
    pub mode: String,
    pub direction: String,
    pub match_count: usize,
    pub next_offset: Option<u64>,
    pub stop_reason: String,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmptyFileInfoDto {
    pub file_open: bool,
    pub slot_id: Option<String>,
    pub focused: bool,
    pub backing: Option<String>,
    pub stale: bool,
    pub is_derived: bool,
    pub ram_bytes: u64,
    pub pinned_bytes: u64,
    pub pins: Vec<PinDto>,
    pub file_path: Option<String>,
    pub workspace_root: String,
    pub file_size: Option<u64>,
    pub view_id: String,
    pub active_view: String,
    pub cursor_offset: u64,
    pub viewport_start: Option<u64>,
    pub viewport_end: Option<u64>,
    pub buffer_capacity: usize,
    pub status: String,
    pub search_history_total: usize,
    pub search_history: Vec<SlotSearchHistoryRowDto>,
}

impl ToonEncode for EmptyFileInfoDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_bool("file_open", false);
        w.write_field_null("slot_id");
        w.write_field_bool("focused", false);
        w.write_field_null("backing");
        w.write_field_bool("stale", false);
        w.write_field_bool("is_derived", false);
        w.write_field_u64("ram_bytes", 0);
        w.write_field_u64("pinned_bytes", 0);
        w.write_empty_array_field("pins");
        w.write_field_null("file_path");
        w.write_field_str("workspace_root", &self.workspace_root);
        w.write_field_null("file_size");
        w.write_field_str("view_id", &self.view_id);
        w.write_field_str("active_view", &self.active_view);
        w.write_field_u64("cursor_offset", self.cursor_offset);
        w.write_field_null("viewport_start");
        w.write_field_null("viewport_end");
        w.write_field_u64("buffer_capacity", self.buffer_capacity as u64);
        w.write_field_str("status", &self.status);
        w.write_field_u64("search_history_total", 0);
        w.write_empty_array_field("search_history");
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SlotInfoDto {
    pub file_open: bool,
    pub slot_id: String,
    pub focused: bool,
    pub backing: String,
    pub stale: bool,
    pub is_derived: bool,
    pub ram_bytes: u64,
    pub pinned_bytes: u64,
    pub pins: Vec<PinDto>,
    pub file_path: String,
    pub workspace_root: String,
    pub file_size: u64,
    pub view_id: String,
    pub active_view: String,
    pub cursor_offset: u64,
    pub viewport_start: u64,
    pub viewport_end: u64,
    pub buffer_capacity: usize,
    pub status: String,
    pub search_history_total: usize,
    pub search_history: Vec<SlotSearchHistoryRowDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginDto>,
}

fn write_pins_table(w: &mut ToonWriter<'_>, pins: &[PinDto]) {
    if pins.is_empty() {
        w.write_empty_array_field("pins");
        return;
    }
    w.write_table_header("pins", pins.len(), &["pin_id", "offset", "len", "label", "stale"]);
    for p in pins {
        w.push_raw("  ");
        w.write_cell_str(&p.pin_id);
        w.push_char('\t');
        w.write_u64(p.offset);
        w.push_char('\t');
        w.write_u64(p.len as u64);
        w.push_char('\t');
        w.write_cell_opt_str(p.label.as_deref());
        w.push_char('\t');
        w.write_cell_bool(p.stale);
        w.push_char('\n');
    }
}

fn write_slot_search_history_table(w: &mut ToonWriter<'_>, rows: &[SlotSearchHistoryRowDto]) {
    if rows.is_empty() {
        w.write_empty_array_field("search_history");
        return;
    }
    w.write_table_header(
        "search_history",
        rows.len(),
        &[
            "seq",
            "query",
            "mode",
            "direction",
            "match_count",
            "next_offset",
            "stop_reason",
            "done",
        ],
    );
    for row in rows {
        w.push_raw("  ");
        w.write_u64(row.seq);
        w.push_char('\t');
        w.write_cell_str(&row.query);
        w.push_char('\t');
        w.write_cell_str(&row.mode);
        w.push_char('\t');
        w.write_cell_str(&row.direction);
        w.push_char('\t');
        w.write_u64(row.match_count as u64);
        w.push_char('\t');
        w.write_cell_opt_u64(row.next_offset);
        w.push_char('\t');
        w.write_cell_str(&row.stop_reason);
        w.push_char('\t');
        w.write_cell_bool(row.done);
        w.push_char('\n');
    }
}

impl ToonEncode for SlotInfoDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_bool("file_open", self.file_open);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_bool("focused", self.focused);
        w.write_field_str("backing", &self.backing);
        w.write_field_bool("stale", self.stale);
        w.write_field_bool("is_derived", self.is_derived);
        w.write_field_u64("ram_bytes", self.ram_bytes);
        w.write_field_u64("pinned_bytes", self.pinned_bytes);
        write_pins_table(w, &self.pins);
        w.write_field_str("file_path", &self.file_path);
        w.write_field_str("workspace_root", &self.workspace_root);
        w.write_field_u64("file_size", self.file_size);
        w.write_field_str("view_id", &self.view_id);
        w.write_field_str("active_view", &self.active_view);
        w.write_field_u64("cursor_offset", self.cursor_offset);
        w.write_field_u64("viewport_start", self.viewport_start);
        w.write_field_u64("viewport_end", self.viewport_end);
        w.write_field_u64("buffer_capacity", self.buffer_capacity as u64);
        w.write_field_str("status", &self.status);
        w.write_field_u64("search_history_total", self.search_history_total as u64);
        write_slot_search_history_table(w, &self.search_history);
        if let Some(origin) = &self.origin {
            w.begin_object_field("origin");
            w.write_field_str("producer", &origin.producer);
            w.write_field_opt_str("source_slot", origin.source_slot.as_deref());
            w.write_field_opt_u64("source_start", origin.source_start);
            w.write_field_opt_u64("source_end", origin.source_end);
            w.end_object_field();
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NavigateOffsetDto {
    pub status: &'static str,
    pub slot_id: String,
    pub cursor_offset: u64,
    pub file_size: u64,
    pub clamped: bool,
}

impl ToonEncode for NavigateOffsetDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_u64("cursor_offset", self.cursor_offset);
        w.write_field_u64("file_size", self.file_size);
        w.write_field_bool("clamped", self.clamped);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SlotRowDto {
    pub slot_id: String,
    pub focused: bool,
    pub path: String,
    pub backing: String,
    pub file_size: u64,
    pub cursor_offset: u64,
    pub view_id: String,
    pub ram_bytes: u64,
    pub pinned_bytes: u64,
    pub pin_count: usize,
    pub stale: bool,
    pub is_derived: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSlotsDto {
    pub focus_slot_id: Option<String>,
    pub slot_count: usize,
    pub total_ram_bytes: u64,
    pub memory_budget_bytes: u64,
    pub slots: Vec<SlotRowDto>,
}

impl ToonEncode for ListSlotsDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_opt_str("focus_slot_id", self.focus_slot_id.as_deref());
        w.write_field_u64("slot_count", self.slot_count as u64);
        w.write_field_u64("total_ram_bytes", self.total_ram_bytes);
        w.write_field_u64("memory_budget_bytes", self.memory_budget_bytes);
        if self.slots.is_empty() {
            w.write_empty_array_field("slots");
            return;
        }
        w.write_table_header(
            "slots",
            self.slots.len(),
            &[
                "slot_id",
                "focused",
                "path",
                "backing",
                "file_size",
                "cursor_offset",
                "view_id",
                "ram_bytes",
                "pinned_bytes",
                "pin_count",
                "stale",
                "is_derived",
            ],
        );
        for s in &self.slots {
            w.push_raw("  ");
            w.write_cell_str(&s.slot_id);
            w.push_char('\t');
            w.write_cell_bool(s.focused);
            w.push_char('\t');
            w.write_cell_str(&s.path);
            w.push_char('\t');
            w.write_cell_str(&s.backing);
            w.push_char('\t');
            w.write_u64(s.file_size);
            w.push_char('\t');
            w.write_u64(s.cursor_offset);
            w.push_char('\t');
            w.write_cell_str(&s.view_id);
            w.push_char('\t');
            w.write_u64(s.ram_bytes);
            w.push_char('\t');
            w.write_u64(s.pinned_bytes);
            w.push_char('\t');
            w.write_u64(s.pin_count as u64);
            w.push_char('\t');
            w.write_cell_bool(s.stale);
            w.push_char('\t');
            w.write_cell_bool(s.is_derived);
            w.push_char('\n');
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CloseSlotDto {
    pub status: &'static str,
    pub closed_slot_id: String,
    pub focus_slot_id: Option<String>,
    pub open_slots: usize,
}

impl ToonEncode for CloseSlotDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("closed_slot_id", &self.closed_slot_id);
        w.write_field_opt_str("focus_slot_id", self.focus_slot_id.as_deref());
        w.write_field_u64("open_slots", self.open_slots as u64);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PinRegionDto {
    pub status: &'static str,
    pub slot_id: String,
    pub pin_id: String,
    pub offset: u64,
    pub len: usize,
    pub label: Option<String>,
    pub stale: bool,
    pub total_ram_bytes: u64,
    pub memory_budget_bytes: u64,
}

impl ToonEncode for PinRegionDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_str("pin_id", &self.pin_id);
        w.write_field_u64("offset", self.offset);
        w.write_field_u64("len", self.len as u64);
        w.write_field_opt_str("label", self.label.as_deref());
        w.write_field_bool("stale", self.stale);
        w.write_field_u64("total_ram_bytes", self.total_ram_bytes);
        w.write_field_u64("memory_budget_bytes", self.memory_budget_bytes);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UnpinRegionDto {
    pub status: &'static str,
    pub slot_id: String,
    pub removed_count: usize,
    pub total_ram_bytes: u64,
}

impl ToonEncode for UnpinRegionDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("status", self.status);
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_u64("removed_count", self.removed_count as u64);
        w.write_field_u64("total_ram_bytes", self.total_ram_bytes);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchMatchRowDto {
    pub offset: u64,
    pub length: u64,
    pub end: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_ascii: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamSearchDto {
    pub slot_id: String,
    pub query: String,
    pub mode: String,
    pub direction: String,
    pub start_offset: u64,
    pub scanned_from: u64,
    pub scanned_to: u64,
    pub next_offset: Option<u64>,
    pub stop_reason: String,
    pub done: bool,
    pub match_count: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_bytes: Option<usize>,
    pub matches: Vec<SearchMatchRowDto>,
}

impl ToonEncode for StreamSearchDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_str("query", &self.query);
        w.write_field_str("mode", &self.mode);
        w.write_field_str("direction", &self.direction);
        w.write_field_u64("start_offset", self.start_offset);
        w.write_field_u64("scanned_from", self.scanned_from);
        w.write_field_u64("scanned_to", self.scanned_to);
        w.write_field_opt_u64("next_offset", self.next_offset);
        w.write_field_str("stop_reason", &self.stop_reason);
        w.write_field_bool("done", self.done);
        w.write_field_u64("match_count", self.match_count as u64);
        w.write_field_bool("truncated", self.truncated);
        let with_ctx = self.context_bytes.is_some_and(|cb| cb > 0);
        if let Some(cb) = self.context_bytes.filter(|&n| n > 0) {
            w.write_field_u64("context_bytes", cb as u64);
        }
        if self.matches.is_empty() {
            w.write_empty_array_field("matches");
            return;
        }
        if with_ctx {
            w.write_table_header(
                "matches",
                self.matches.len(),
                &["offset", "length", "end", "ctx_start", "ctx_hex", "ctx_ascii"],
            );
        } else {
            w.write_table_header("matches", self.matches.len(), &["offset", "length", "end"]);
        }
        for m in &self.matches {
            w.push_raw("  ");
            w.write_u64(m.offset);
            w.push_char('\t');
            w.write_u64(m.length);
            w.push_char('\t');
            w.write_u64(m.end);
            if with_ctx {
                w.push_char('\t');
                w.write_cell_opt_u64(m.ctx_start);
                w.push_char('\t');
                w.write_cell_str(m.ctx_hex.as_deref().unwrap_or(""));
                w.push_char('\t');
                w.write_cell_str(m.ctx_ascii.as_deref().unwrap_or(""));
            }
            w.push_char('\n');
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossSlotMatchRowDto {
    pub slot_id: String,
    pub offset: u64,
    pub length: u64,
    pub end: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctx_ascii: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossSlotSearchDto {
    pub scope: String,
    pub query: String,
    pub mode: String,
    pub direction: String,
    pub slots_scanned: Vec<String>,
    pub slots_completed: Vec<String>,
    pub slots_remaining: Vec<String>,
    pub next_slot_id: Option<String>,
    pub next_offset: Option<u64>,
    pub bytes_scanned: u64,
    pub stop_reason: String,
    pub done: bool,
    pub match_count: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_bytes: Option<usize>,
    pub matches: Vec<CrossSlotMatchRowDto>,
}

fn write_cross_slot_matches_table(
    w: &mut ToonWriter<'_>,
    with_ctx: bool,
    matches: &[CrossSlotMatchRowDto],
) {
    if matches.is_empty() {
        w.write_empty_array_field("matches");
        return;
    }
    if with_ctx {
        w.write_table_header(
            "matches",
            matches.len(),
            &["slot_id", "offset", "length", "end", "ctx_start", "ctx_hex", "ctx_ascii"],
        );
    } else {
        w.write_table_header("matches", matches.len(), &["slot_id", "offset", "length", "end"]);
    }
    for m in matches {
        w.push_raw("  ");
        w.write_cell_str(&m.slot_id);
        w.push_char('\t');
        w.write_u64(m.offset);
        w.push_char('\t');
        w.write_u64(m.length);
        w.push_char('\t');
        w.write_u64(m.end);
        if with_ctx {
            w.push_char('\t');
            w.write_cell_opt_u64(m.ctx_start);
            w.push_char('\t');
            w.write_cell_str(m.ctx_hex.as_deref().unwrap_or(""));
            w.push_char('\t');
            w.write_cell_str(m.ctx_ascii.as_deref().unwrap_or(""));
        }
        w.push_char('\n');
    }
}

impl ToonEncode for CrossSlotSearchDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("scope", &self.scope);
        w.write_field_str("query", &self.query);
        w.write_field_str("mode", &self.mode);
        w.write_field_str("direction", &self.direction);
        w.write_str_array_field("slots_scanned", &self.slots_scanned);
        w.write_str_array_field("slots_completed", &self.slots_completed);
        w.write_str_array_field("slots_remaining", &self.slots_remaining);
        w.write_field_opt_str("next_slot_id", self.next_slot_id.as_deref());
        w.write_field_opt_u64("next_offset", self.next_offset);
        w.write_field_u64("bytes_scanned", self.bytes_scanned);
        w.write_field_str("stop_reason", &self.stop_reason);
        w.write_field_bool("done", self.done);
        w.write_field_u64("match_count", self.match_count as u64);
        w.write_field_bool("truncated", self.truncated);
        let with_ctx = self.context_bytes.is_some_and(|cb| cb > 0);
        if let Some(cb) = self.context_bytes.filter(|&n| n > 0) {
            w.write_field_u64("context_bytes", cb as u64);
        }
        write_cross_slot_matches_table(w, with_ctx, &self.matches);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffRowDto {
    pub offset_a: u64,
    pub offset_b: u64,
    pub length: u64,
    pub hex_a: String,
    pub hex_b: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamDiffDto {
    pub slot_a: String,
    pub slot_b: String,
    pub file_size_a: u64,
    pub file_size_b: u64,
    pub start_offset_a: u64,
    pub start_offset_b: u64,
    pub bytes_compared: u64,
    pub next_offset_a: Option<u64>,
    pub next_offset_b: Option<u64>,
    pub remaining_len_a: u64,
    pub remaining_len_b: u64,
    pub tail_a_bytes: u64,
    pub tail_b_bytes: u64,
    pub equal: bool,
    pub open_run_split: bool,
    pub stop_reason: String,
    pub done: bool,
    pub diff_count: usize,
    pub diffs: Vec<DiffRowDto>,
}

impl ToonEncode for StreamDiffDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("slot_a", &self.slot_a);
        w.write_field_str("slot_b", &self.slot_b);
        w.write_field_u64("file_size_a", self.file_size_a);
        w.write_field_u64("file_size_b", self.file_size_b);
        w.write_field_u64("start_offset_a", self.start_offset_a);
        w.write_field_u64("start_offset_b", self.start_offset_b);
        w.write_field_u64("bytes_compared", self.bytes_compared);
        w.write_field_opt_u64("next_offset_a", self.next_offset_a);
        w.write_field_opt_u64("next_offset_b", self.next_offset_b);
        w.write_field_u64("remaining_len_a", self.remaining_len_a);
        w.write_field_u64("remaining_len_b", self.remaining_len_b);
        w.write_field_u64("tail_a_bytes", self.tail_a_bytes);
        w.write_field_u64("tail_b_bytes", self.tail_b_bytes);
        w.write_field_bool("equal", self.equal);
        w.write_field_bool("open_run_split", self.open_run_split);
        w.write_field_str("stop_reason", &self.stop_reason);
        w.write_field_bool("done", self.done);
        w.write_field_u64("diff_count", self.diff_count as u64);
        if self.diffs.is_empty() {
            w.write_empty_array_field("diffs");
            return;
        }
        w.write_table_header(
            "diffs",
            self.diffs.len(),
            &["offset_a", "offset_b", "length", "hex_a", "hex_b"],
        );
        for d in &self.diffs {
            w.push_raw("  ");
            w.write_u64(d.offset_a);
            w.push_char('\t');
            w.write_u64(d.offset_b);
            w.push_char('\t');
            w.write_u64(d.length);
            w.push_char('\t');
            w.write_cell_str(&d.hex_a);
            w.push_char('\t');
            w.write_cell_str(&d.hex_b);
            w.push_char('\n');
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadBytesDto {
    pub slot_id: String,
    pub offset: u64,
    pub length: usize,
    pub file_size: u64,
    pub eof: bool,
    pub stale: bool,
    pub hex: String,
    pub ascii: String,
}

impl ToonEncode for ReadBytesDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_u64("offset", self.offset);
        w.write_field_u64("length", self.length as u64);
        w.write_field_u64("file_size", self.file_size);
        w.write_field_bool("eof", self.eof);
        w.write_field_bool("stale", self.stale);
        w.write_field_str("hex", &self.hex);
        w.write_field_str("ascii", &self.ascii);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadContextDto {
    pub slot_id: String,
    pub anchor_offset: u64,
    pub window_start: u64,
    pub window_end: u64,
    pub length: usize,
    pub before_len: usize,
    pub after_len: usize,
    pub file_size: u64,
    pub bof: bool,
    pub eof: bool,
    pub stale: bool,
    pub before_hex: String,
    pub before_ascii: String,
    pub after_hex: String,
    pub after_ascii: String,
}

impl ToonEncode for ReadContextDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_u64("anchor_offset", self.anchor_offset);
        w.write_field_u64("window_start", self.window_start);
        w.write_field_u64("window_end", self.window_end);
        w.write_field_u64("length", self.length as u64);
        w.write_field_u64("before_len", self.before_len as u64);
        w.write_field_u64("after_len", self.after_len as u64);
        w.write_field_u64("file_size", self.file_size);
        w.write_field_bool("bof", self.bof);
        w.write_field_bool("eof", self.eof);
        w.write_field_bool("stale", self.stale);
        w.write_field_str("before_hex", &self.before_hex);
        w.write_field_str("before_ascii", &self.before_ascii);
        w.write_field_str("after_hex", &self.after_hex);
        w.write_field_str("after_ascii", &self.after_ascii);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHistoryRowDto {
    pub seq: u64,
    pub query: String,
    pub mode: String,
    pub direction: String,
    pub start_offset: u64,
    pub next_offset: Option<u64>,
    pub match_count: usize,
    pub first_match_offset: Option<u64>,
    pub last_match_offset: Option<u64>,
    pub bytes_scanned: u64,
    pub stop_reason: String,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHistoryDto {
    pub slot_id: String,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleared_count: Option<usize>,
    pub entries: Vec<SearchHistoryRowDto>,
}

impl ToonEncode for SearchHistoryDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("slot_id", &self.slot_id);
        w.write_field_u64("total", self.total as u64);
        if let Some(cleared) = self.cleared_count {
            w.write_field_u64("cleared_count", cleared as u64);
        }
        if self.entries.is_empty() {
            w.write_empty_array_field("entries");
            return;
        }
        w.write_table_header(
            "entries",
            self.entries.len(),
            &[
                "seq",
                "query",
                "mode",
                "direction",
                "start_offset",
                "next_offset",
                "match_count",
                "first_match_offset",
                "last_match_offset",
                "bytes_scanned",
                "stop_reason",
                "done",
            ],
        );
        for e in &self.entries {
            w.push_raw("  ");
            w.write_u64(e.seq);
            w.push_char('\t');
            w.write_cell_str(&e.query);
            w.push_char('\t');
            w.write_cell_str(&e.mode);
            w.push_char('\t');
            w.write_cell_str(&e.direction);
            w.push_char('\t');
            w.write_u64(e.start_offset);
            w.push_char('\t');
            w.write_cell_opt_u64(e.next_offset);
            w.push_char('\t');
            w.write_u64(e.match_count as u64);
            w.push_char('\t');
            w.write_cell_opt_u64(e.first_match_offset);
            w.push_char('\t');
            w.write_cell_opt_u64(e.last_match_offset);
            w.push_char('\t');
            w.write_u64(e.bytes_scanned);
            w.push_char('\t');
            w.write_cell_str(&e.stop_reason);
            w.push_char('\t');
            w.write_cell_bool(e.done);
            w.push_char('\n');
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFileRowDto {
    pub path: String,
    pub size_bytes: u64,
    pub is_binary: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFilesDto {
    pub workspace_root: String,
    pub count: usize,
    pub truncated: bool,
    pub files: Vec<WorkspaceFileRowDto>,
}

impl ToonEncode for WorkspaceFilesDto {
    fn encode_toon(&self, w: &mut ToonWriter<'_>) {
        w.write_field_str("workspace_root", &self.workspace_root);
        w.write_field_u64("count", self.count as u64);
        w.write_field_bool("truncated", self.truncated);
        if self.files.is_empty() {
            w.write_empty_array_field("files");
            return;
        }
        w.write_table_header(
            "files",
            self.files.len(),
            &["path", "size_bytes", "is_binary"],
        );
        for f in &self.files {
            w.push_raw("  ");
            w.write_cell_str(&f.path);
            w.push_char('\t');
            w.write_u64(f.size_bytes);
            w.push_char('\t');
            w.write_cell_bool(f.is_binary);
            w.push_char('\n');
        }
    }
}
