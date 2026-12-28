//! Zero-allocation TOON v4.4 streaming encoder.
//!
//! Writes official tab-delimited TOON v4.4 directly into caller-supplied
//! `&mut String` buffers without intermediate `String` or `Vec<String>` heap
//! allocations and without any runtime third-party TOON crate dependency.

use std::fmt::Write;

use crate::buffered_file::GrepMatch;
use crate::config::{
    PaneMetadata, HEX_NIBBLE_MASK, HEX_NIBBLE_SHIFT, TOON_HEX_STACK_BUF_LEN,
    TOON_MAX_VIEWPORT_PANES, TOON_MIN_HEX_DIGITS, TOON_SCRATCH_MAX_RETAIN_BYTES,
    TOON_SCRATCH_SHRINK_TARGET_BYTES,
};

const HEX_LOWER_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Encodes a byte slice as compact lowercase hexadecimal for TOON v4.4 tabular rows.
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX_LOWER_DIGITS[(b >> HEX_NIBBLE_SHIFT) as usize] as char);
        out.push(HEX_LOWER_DIGITS[(b & HEX_NIBBLE_MASK) as usize] as char);
    }
    out
}

/// Zero-allocation TOON v4.4 writer borrowing a caller-owned `&mut String`.
pub struct ToonWriter<'a> {
    out: &'a mut String,
    indent: usize,
}

impl<'a> ToonWriter<'a> {
    /// Wraps a pre-allocated `&mut String` buffer at indentation depth 0.
    pub fn new(out: &'a mut String) -> Self {
        Self { out, indent: 0 }
    }

    /// Writes a TOON v4.4 key-value line (`key: value\n`) directly into `out`.
    pub fn write_field_str(&mut self, key: &str, value: &str) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str(": ");
        self.write_scalar_str(value, '\t');
        self.out.push('\n');
    }

    /// Writes a TOON v4.4 unsigned integer field line (`key: <u64>\n`).
    pub fn write_field_u64(&mut self, key: &str, value: u64) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str(": ");
        let _ = write!(self.out, "{}", value);
        self.out.push('\n');
    }

    /// Writes a TOON v4.4 boolean field line (`key: true|false\n`).
    pub fn write_field_bool(&mut self, key: &str, value: bool) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str(if value { ": true\n" } else { ": false\n" });
    }

    /// Writes a TOON v4.4 tab-delimited tabular array header (`key[N\t]{c1\tc2}:\n`).
    pub fn write_table_header(&mut self, key: &str, row_count: usize, columns: &[&str]) {
        self.write_indent();
        self.write_key(key);
        let _ = write!(self.out, "[{}\t]{{", row_count);
        for (idx, col) in columns.iter().enumerate() {
            if idx > 0 {
                self.out.push('\t');
            }
            self.write_key(col);
        }
        self.out.push_str("}:\n");
    }

    /// Writes a single tab-delimited table cell string directly into `out`.
    pub fn write_cell_str(&mut self, value: &str) {
        self.write_scalar_str(value, '\t');
    }

    /// Writes two spaces for each indentation level currently active.
    pub fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
    }

    /// Appends raw text directly to the underlying buffer (used for tabs/newlines).
    pub fn push_raw(&mut self, s: &str) {
        self.out.push_str(s);
    }

    /// Appends a single character directly to the underlying buffer.
    pub fn push_char(&mut self, ch: char) {
        self.out.push(ch);
    }

    /// Appends a decimal unsigned integer directly to the underlying buffer.
    pub fn write_u64(&mut self, value: u64) {
        let _ = write!(self.out, "{}", value);
    }

    /// Appends a canonical lowercase `0x`-prefixed hexadecimal unsigned integer directly to the underlying buffer.
    pub fn write_hex_u64(&mut self, value: u64) {
        let _ = write!(self.out, "0x{:x}", value);
    }

    /// Writes a TOON v4.4 null field (`key: null\n`).
    pub fn write_field_null(&mut self, key: &str) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str(": null\n");
    }

    /// Writes an optional string field (`key: value\n` or `key: null\n`).
    pub fn write_field_opt_str(&mut self, key: &str, value: Option<&str>) {
        match value {
            Some(v) => self.write_field_str(key, v),
            None => self.write_field_null(key),
        }
    }

    /// Writes an optional unsigned integer field (`key: <u64>\n` or `key: null\n`).
    pub fn write_field_opt_u64(&mut self, key: &str, value: Option<u64>) {
        match value {
            Some(v) => self.write_field_u64(key, v),
            None => self.write_field_null(key),
        }
    }

    /// Writes a TOON v4.4 inline string array field (`key[0\t]:\n` or `key[N\t]: a\tb\n`).
    pub fn write_str_array_field(&mut self, key: &str, items: &[String]) {
        self.write_indent();
        self.write_key(key);
        let _ = write!(self.out, "[{}\t]", items.len());
        if items.is_empty() {
            self.out.push_str(":\n");
            return;
        }
        self.out.push_str(": ");
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                self.out.push('\t');
            }
            self.write_scalar_str(item, '\t');
        }
        self.out.push('\n');
    }

    /// Writes an empty TOON v4.4 array field (`key[0\t]:\n`).
    pub fn write_empty_array_field(&mut self, key: &str) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str("[0\t]:\n");
    }

    /// Starts an indented nested object field (`key:\n`) and increments indentation.
    pub fn begin_object_field(&mut self, key: &str) {
        self.write_indent();
        self.write_key(key);
        self.out.push_str(":\n");
        self.indent += 1;
    }

    /// Ends a nested object field and decrements indentation.
    pub fn end_object_field(&mut self) {
        self.indent = self.indent.saturating_sub(1);
    }

    /// Writes a boolean cell inside a tabular row.
    pub fn write_cell_bool(&mut self, value: bool) {
        self.out.push_str(if value { "true" } else { "false" });
    }

    /// Writes an optional string cell inside a tabular row (`null` if `None`).
    pub fn write_cell_opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(v) => self.write_scalar_str(v, '\t'),
            None => self.out.push_str("null"),
        }
    }

    /// Writes an optional unsigned integer cell inside a tabular row (`null` if `None`).
    pub fn write_cell_opt_u64(&mut self, value: Option<u64>) {
        match value {
            Some(v) => self.write_u64(v),
            None => self.out.push_str("null"),
        }
    }

    /// Recursively encodes any `&serde_json::Value` into tab-delimited TOON v4.4
    /// directly into `self.out` without cloning the tree or allocating `Vec<String>`.
    pub(crate) fn write_json_value(&mut self, value: &serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => self.write_json_object(map),
            serde_json::Value::Array(items) => self.write_json_array(None, items),
            other => {
                self.write_indent();
                self.write_json_primitive(other, '\t');
                self.out.push('\n');
            }
        }
    }

    fn write_json_object(&mut self, map: &serde_json::Map<String, serde_json::Value>) {
        for (key, val) in map {
            self.write_json_entry(key, val, false);
        }
    }

    fn write_json_entry(&mut self, key: &str, val: &serde_json::Value, inline_list_prefix: bool) {
        match val {
            serde_json::Value::Array(items) => {
                if inline_list_prefix {
                    self.write_list_item_prefix();
                }
                self.write_json_array_with_prefix(Some(key), items, inline_list_prefix);
            }
            serde_json::Value::Object(child) => {
                self.write_entry_prefix(inline_list_prefix);
                self.write_key(key);
                self.out.push_str(":\n");
                if !child.is_empty() {
                    self.indent += 1;
                    self.write_json_object(child);
                    self.indent -= 1;
                }
            }
            primitive => {
                self.write_entry_prefix(inline_list_prefix);
                self.write_key(key);
                self.out.push_str(": ");
                self.write_json_primitive(primitive, '\t');
                self.out.push('\n');
            }
        }
    }

    fn write_entry_prefix(&mut self, inline_list_prefix: bool) {
        if inline_list_prefix {
            self.write_list_item_prefix();
        } else {
            self.write_indent();
        }
    }

    fn write_list_item_prefix(&mut self) {
        self.write_indent();
        self.out.push_str("- ");
    }

    fn write_json_array(&mut self, key: Option<&str>, items: &[serde_json::Value]) {
        self.write_json_array_with_prefix(key, items, false);
    }

    fn write_json_array_with_prefix(
        &mut self,
        key: Option<&str>,
        items: &[serde_json::Value],
        already_indented: bool,
    ) {
        if items.is_empty() {
            self.write_array_head_start(key, 0, already_indented);
            self.out.push_str(":\n");
            return;
        }
        if let Some(first_map) = tabular_object_header(items) {
            self.write_tabular_json_array(key, first_map, items, already_indented);
            return;
        }
        if items.iter().all(is_json_primitive) {
            self.write_inline_primitive_array(key, items, already_indented);
            return;
        }
        self.write_list_json_array(key, items, already_indented);
    }

    fn write_array_head_start(&mut self, key: Option<&str>, len: usize, already_indented: bool) {
        if !already_indented {
            self.write_indent();
        }
        if let Some(k) = key {
            self.write_key(k);
        }
        let _ = write!(self.out, "[{}\t]", len);
    }

    fn write_tabular_json_array(
        &mut self,
        key: Option<&str>,
        first_map: &serde_json::Map<String, serde_json::Value>,
        items: &[serde_json::Value],
        already_indented: bool,
    ) {
        self.write_array_head_start(key, items.len(), already_indented);
        self.out.push('{');
        for (idx, col) in first_map.keys().enumerate() {
            if idx > 0 {
                self.out.push('\t');
            }
            self.write_key(col);
        }
        self.out.push_str("}:\n");

        self.indent += 1;
        for item in items {
            if let serde_json::Value::Object(row_map) = item {
                self.write_tabular_row(first_map, row_map);
            }
        }
        self.indent -= 1;
    }

    fn write_tabular_row(
        &mut self,
        schema_map: &serde_json::Map<String, serde_json::Value>,
        row_map: &serde_json::Map<String, serde_json::Value>,
    ) {
        self.write_indent();
        for (idx, col) in schema_map.keys().enumerate() {
            if idx > 0 {
                self.out.push('\t');
            }
            if let Some(cell) = row_map.get(col) {
                self.write_json_primitive(cell, '\t');
            } else {
                self.out.push_str("null");
            }
        }
        self.out.push('\n');
    }

    fn write_inline_primitive_array(
        &mut self,
        key: Option<&str>,
        items: &[serde_json::Value],
        already_indented: bool,
    ) {
        self.write_array_head_start(key, items.len(), already_indented);
        self.out.push_str(": ");
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                self.out.push('\t');
            }
            self.write_json_primitive(item, '\t');
        }
        self.out.push('\n');
    }

    fn write_list_json_array(
        &mut self,
        key: Option<&str>,
        items: &[serde_json::Value],
        already_indented: bool,
    ) {
        self.write_array_head_start(key, items.len(), already_indented);
        self.out.push_str(":\n");
        self.indent += 1;
        for item in items {
            self.write_list_item(item);
        }
        self.indent -= 1;
    }

    fn write_list_item(&mut self, item: &serde_json::Value) {
        match item {
            serde_json::Value::Object(map) => self.write_list_object_item(map),
            serde_json::Value::Array(nested) => {
                self.write_list_item_prefix();
                self.write_json_array_with_prefix(None, nested, true);
            }
            primitive => {
                self.write_list_item_prefix();
                self.write_json_primitive(primitive, '\t');
                self.out.push('\n');
            }
        }
    }

    fn write_list_object_item(&mut self, map: &serde_json::Map<String, serde_json::Value>) {
        let mut iter = map.iter();
        let Some((first_key, first_val)) = iter.next() else {
            self.write_indent();
            self.out.push_str("-\n");
            return;
        };
        self.write_json_entry(first_key, first_val, true);
        self.indent += 1;
        for (k, v) in iter {
            self.write_json_entry(k, v, false);
        }
        self.indent -= 1;
    }

    fn write_json_primitive(&mut self, val: &serde_json::Value, delimiter: char) {
        match val {
            serde_json::Value::Null => self.out.push_str("null"),
            serde_json::Value::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            serde_json::Value::Number(n) => self.write_json_number(n),
            serde_json::Value::String(s) => self.write_scalar_str(s, delimiter),
            _ => self.out.push_str("null"),
        }
    }

    fn write_json_number(&mut self, num: &serde_json::Number) {
        if let Some(i) = num.as_i64() {
            let _ = write!(self.out, "{}", i);
        } else if let Some(u) = num.as_u64() {
            let _ = write!(self.out, "{}", u);
        } else if let Some(f) = num.as_f64() {
            if !f.is_finite() {
                self.out.push_str("null");
            } else if f == 0.0 {
                self.out.push('0');
            } else {
                let _ = write!(self.out, "{}", f);
            }
        } else {
            self.out.push_str("null");
        }
    }

    fn write_key(&mut self, key: &str) {
        if is_unquoted_key_safe(key) {
            self.out.push_str(key);
        } else {
            self.write_quoted_escaped(key);
        }
    }

    fn write_scalar_str(&mut self, value: &str, delimiter: char) {
        if needs_quoting(value, delimiter) {
            self.write_quoted_escaped(value);
        } else {
            self.out.push_str(value);
        }
    }

    fn write_quoted_escaped(&mut self, value: &str) {
        self.out.push('"');
        for ch in value.chars() {
            match ch {
                '\\' => self.out.push_str("\\\\"),
                '"' => self.out.push_str("\\\""),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                other => self.out.push(other),
            }
        }
        self.out.push('"');
    }
}

/// Shared zero-allocation helper writing TOON v4.4 viewport metadata and
/// `rows[N\t]{col1\tcol2...}:` header into a transformer's pre-allocated `agent_buffer`.
pub fn write_viewport_toon_header(
    out: &mut String,
    panes: &[PaneMetadata],
    row_count: usize,
    bytes_len: usize,
    start_offset: u64,
    cursor_offset: u64,
    matches: &[GrepMatch],
    active_match_idx: Option<usize>,
) {
    let mut writer = ToonWriter::new(out);
    let mut hex_buf = [0u8; TOON_HEX_STACK_BUF_LEN];

    writer.write_field_str("start_offset", format_hex_u64(start_offset, &mut hex_buf));
    writer.write_field_u64("length", bytes_len as u64);
    writer.write_field_str("cursor_offset", format_hex_u64(cursor_offset, &mut hex_buf));

    if let Some(act_idx) = active_match_idx {
        if let Some(m) = matches.get(act_idx) {
            writer.write_field_str("active_match_start", format_hex_u64(m.start, &mut hex_buf));
            writer.write_field_str("active_match_end", format_hex_u64(m.end, &mut hex_buf));
            writer.write_field_u64("active_match_index", (act_idx + 1) as u64);
            writer.write_field_u64("match_count", matches.len() as u64);
        }
    }

    let mut cols: [&str; TOON_MAX_VIEWPORT_PANES] = [""; TOON_MAX_VIEWPORT_PANES];
    let col_count = panes.len().min(TOON_MAX_VIEWPORT_PANES);
    for idx in 0..col_count {
        cols[idx] = panes[idx].header.as_ref();
    }
    if row_count == 0 {
        writer.write_empty_array_field("rows");
    } else {
        writer.write_table_header("rows", row_count, &cols[..col_count]);
    }
}

/// Caps high-water memory retention on reusable MCP scratch buffers after a huge response.
pub(crate) fn shrink_toon_scratch_if_oversized(buf: &mut String) {
    if buf.capacity() > TOON_SCRATCH_MAX_RETAIN_BYTES {
        buf.clear();
        buf.shrink_to(TOON_SCRATCH_SHRINK_TARGET_BYTES);
    }
}

fn format_hex_u64(value: u64, buf: &mut [u8; TOON_HEX_STACK_BUF_LEN]) -> &str {
    buf[0] = b'0';
    buf[1] = b'x';

    let mut digits = [b'0'; 16];
    let mut v = value;
    let mut count = 0usize;
    while v > 0 && count < 16 {
        digits[count] = HEX_LOWER_DIGITS[(v & 0x0F) as usize];
        v >>= crate::config::HEX_CHAR_DIVISOR;
        count += 1;
    }
    let total_digits = count.max(TOON_MIN_HEX_DIGITS);
    for idx in 0..total_digits {
        buf[2 + idx] = digits[total_digits - 1 - idx];
    }
    std::str::from_utf8(&buf[..2 + total_digits]).unwrap_or("0x00000000")
}

fn is_json_primitive(val: &serde_json::Value) -> bool {
    matches!(
        val,
        serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::String(_)
    )
}

fn tabular_object_header(
    items: &[serde_json::Value],
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    let serde_json::Value::Object(first_map) = items.first()? else {
        return None;
    };
    if first_map.is_empty() || !first_map.values().all(is_json_primitive) {
        return None;
    }
    for item in &items[1..] {
        let serde_json::Value::Object(map) = item else {
            return None;
        };
        if map.len() != first_map.len() {
            return None;
        }
        let all_match = first_map
            .keys()
            .all(|k| map.get(k).is_some_and(is_json_primitive));
        if !all_match {
            return None;
        }
    }
    Some(first_map)
}

fn is_unquoted_key_safe(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
}

fn needs_quoting(value: &str, delimiter: char) -> bool {
    if value.is_empty() {
        return true;
    }
    if value.starts_with(char::is_whitespace) || value.ends_with(char::is_whitespace) {
        return true;
    }
    if value.starts_with('-') || matches!(value, "true" | "false" | "null") {
        return true;
    }
    if looks_like_number(value) {
        return true;
    }
    value.chars().any(|ch| is_special_toon_char(ch, delimiter))
}

fn is_special_toon_char(ch: char, delimiter: char) -> bool {
    ch == delimiter
        || matches!(
            ch,
            ':' | '"' | '\\' | '[' | ']' | '{' | '}' | '\n' | '\r' | '\t'
        )
        || (ch as u32) < 32
        || (ch as u32) == 127
}

fn looks_like_number(s: &str) -> bool {
    let bytes = s.as_bytes();
    let start = if bytes.first() == Some(&b'-') { 1 } else { 0 };
    if start >= bytes.len() || !bytes[start].is_ascii_digit() {
        return false;
    }
    if bytes[start] == b'0' && bytes[start + 1..].iter().all(u8::is_ascii_digit) {
        return true;
    }
    s.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode_to_toon(val: &serde_json::Value) -> String {
        let mut buf = String::new();
        ToonWriter::new(&mut buf).write_json_value(val);
        buf
    }

    #[test]
    fn test_oracle_roundtrip_flat_and_tabular_objects() {
        let payloads = [
            json!({
                "status": "ok",
                "file_path": "/tmp/sample.bin",
                "file_size": 1024,
                "cursor_offset": 0,
                "active_view": "core.hex_symbol",
                "engine_status": "Ready"
            }),
            json!({
                "views": [
                    {"id": "core.hex_symbol", "name": "Hex", "description": "Hexadecimal view"},
                    {"id": "core.plain_text", "name": "Plain Text", "description": "UTF-8 text view"}
                ]
            }),
            json!({
                "query": "DE AD",
                "mode": "hex",
                "start_offset": 0,
                "match_count": 2,
                "truncated": false,
                "matches": [
                    {"offset": 16, "length": 2, "end": 18},
                    {"offset": 64, "length": 2, "end": 66}
                ]
            }),
            json!({
                "status": "ok",
                "view_id": "plugin.elf",
                "active_view_tools": ["plugin_elf__headers", "plugin_elf__sections"]
            }),
            json!({
                "file_open": false,
                "file_path": null,
                "file_size": null,
                "empty_arr": [],
                "empty_obj": {}
            }),
        ];

        for expected in payloads {
            let toon = encode_to_toon(&expected);
            let decoded: serde_json::Value =
                toon_format::decode_default(&toon).unwrap_or_else(|e| {
                    panic!("toon-format failed to decode:\n{}\nerror: {}", toon, e)
                });
            assert_eq!(decoded, expected, "Mismatch for TOON:\n{}", toon);
        }
    }

    #[test]
    fn test_oracle_roundtrip_quoting_and_escaping_edge_cases() {
        let expected = json!({
            "empty": "",
            "leading_space": " hello",
            "trailing_space": "hello ",
            "bool_like": "true",
            "null_like": "null",
            "num_like": "42",
            "zero_pad": "007",
            "dash_start": "- item",
            "colon": "a:b",
            "quotes": "say \"hi\" \\ bye",
            "tab_and_newline": "col1\tcol2\nline2\r",
            "brackets": "[0]{a}",
            "comma_ok": "hello, world",
            "weird key": "value",
            "rows": [
                {"Line": "1", "Text": "hello \"quoted\" \t \\ path: C:\\test"},
                {"Line": "2", "Text": "true"},
                {"Line": "3", "Text": ""}
            ]
        });

        let toon = encode_to_toon(&expected);
        let decoded: serde_json::Value = toon_format::decode_default(&toon)
            .unwrap_or_else(|e| panic!("toon-format failed to decode:\n{}\nerror: {}", toon, e));
        assert_eq!(decoded, expected, "Mismatch for TOON:\n{}", toon);
    }

    #[test]
    fn test_oracle_roundtrip_nested_and_mixed_arrays() {
        let expected = json!({
            "meta": {
                "version": 1,
                "nested": { "flag": true }
            },
            "mixed": [
                1,
                "two",
                {"a": 1, "b": [10, 20]},
                {"only_a": "x"}
            ]
        });

        let toon = encode_to_toon(&expected);
        let decoded: serde_json::Value = toon_format::decode_default(&toon)
            .unwrap_or_else(|e| panic!("toon-format failed to decode:\n{}\nerror: {}", toon, e));
        assert_eq!(decoded, expected, "Mismatch for TOON:\n{}", toon);
    }
}
