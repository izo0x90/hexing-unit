//! Canonical declarative binary struct schema AST with strict JSON + TOML dual parsing.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

pub const MAX_SCHEMA_BYTES: usize = 256 * 1024;
pub const MAX_TOOL_ARGS_BYTES: usize = MAX_SCHEMA_BYTES + 4096;
pub const MAX_SCHEMA_FIELDS: usize = 512;
pub const MAX_SCHEMA_NAMED_DEFS: usize = 64;
pub const MAX_EVAL_DEPTH: usize = 16;
pub const MAX_EVAL_ROWS: usize = 512;
pub const DEFAULT_MAX_ROWS: usize = 256;
pub const MAX_ARRAY_ELEMENTS: usize = 256;
pub const MAX_EVAL_STEPS: usize = 4096;
pub const MAX_BYTES_FIELD_LEN: usize = 64 * 1024;
pub const MAX_UTF16_UNITS: usize = MAX_BYTES_FIELD_LEN / 2;
pub const MAX_CSTR_LEN: usize = 4096;
pub const DEFAULT_CSTR_LEN: usize = 256;
pub const MAX_UTF16_CSTR_UNITS: usize = 2048;
pub const DEFAULT_UTF16_CSTR_UNITS: usize = 256;
pub const MAX_EXPECT_HEX_BYTES: usize = 4096;
pub const MAX_SLICE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TOTAL_DECODED_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RAW_HEX_PREVIEW_BYTES: usize = 32;
pub const MAX_VALUE_DISPLAY_CHARS: usize = 256;
pub const MAX_TABLE_ENTRIES: usize = 256;
pub const MAX_WHEN_IN_VALUES: usize = 64;
pub const MAX_VALIDATION_ERRORS: usize = 64;
pub const MAX_SCOPE_HINT_NAMES: usize = 16;
pub const MAX_SCHEMA_NESTING_DEPTH: usize = 48;

const RADIX_HEX: u32 = 16;
const UTF8_BOM: char = '\u{FEFF}';

/// Byte order for multi-byte numeric fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Endian {
    #[default]
    Le,
    Be,
}

impl Endian {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "le" | "little" => Some(Self::Le),
            "be" | "big" => Some(Self::Be),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Le => "le",
            Self::Be => "be",
        }
    }
}

impl<'de> Deserialize<'de> for Endian {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .ok_or_else(|| de::Error::custom(format!("invalid endian '{}': expected le, little, be, or big", s)))
    }
}

/// Lossless integer literal accepting JSON/TOML integers AND hex/decimal strings (supporting
/// both negative `i64` and unsigned `u64::MAX` identically across JSON and TOML 0.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct IntLit(pub i128);

pub fn parse_int_lit_str(raw: &str) -> Result<i128, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty integer literal".to_string());
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (radix, body) = if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (RADIX_HEX, hex)
    } else {
        (RADIX_DEC, rest)
    };
    if body.starts_with('_') || body.ends_with('_') {
        return Err("invalid integer literal underscore placement".to_string());
    }
    let digits: String = body.chars().filter(|&c| c != '_').collect();
    let valid_digits = if radix == RADIX_HEX {
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    };
    if !valid_digits {
        return Err("invalid integer literal".to_string());
    }
    let mag = u128::from_str_radix(&digits, radix)
        .map_err(|_| "integer literal out of range".to_string())?;
    let val = if neg {
        let signed = i128::try_from(mag).map_err(|_| "integer literal out of range".to_string())?;
        signed.checked_neg().ok_or_else(|| "integer literal out of range".to_string())?
    } else {
        i128::try_from(mag).map_err(|_| "integer literal out of range".to_string())?
    };
    if val < i128::from(i64::MIN) || val > i128::from(u64::MAX) {
        return Err("integer literal outside supported i64..=u64 range".to_string());
    }
    Ok(val)
}

struct IntLitVisitor;

impl<'de> Visitor<'de> for IntLitVisitor {
    type Value = IntLit;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an integer or decimal/0xHEX string")
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(IntLit(i128::from(v)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(IntLit(i128::from(v)))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        parse_int_lit_str(v).map(IntLit).map_err(de::Error::custom)
    }
}

impl<'de> Deserialize<'de> for IntLit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(IntLitVisitor)
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_default_display(v: &DisplayFormat) -> bool {
    *v == DisplayFormat::Auto
}

fn is_default_offset_base(v: &OffsetBase) -> bool {
    *v == OffsetBase::SliceStart
}

/// Top-level declarative binary struct schema.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StructSchema {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub endian: Endian,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magic: Option<MagicSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub enums: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bitflags: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub structs: BTreeMap<String, Vec<FieldSpec>>,
    pub fields: Vec<FieldSpec>,
}

/// Optional template auto-detection magic prefix specification.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MagicSpec {
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub offset: u64,
    pub hex: String,
}

/// Dynamic endianness switch driven by a previously decoded integer field (e.g. ELF `ei_data`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EndianSwitch {
    pub field: String,
    pub le: IntLit,
    pub be: IntLit,
}

/// Base anchor for dynamic `offset: { from_field }` jumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OffsetBase {
    #[default]
    SliceStart,
    StructStart,
    Here,
    FileStart,
}

/// Structured dynamic offset jump object.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OffsetFromField {
    pub from_field: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub add: i64,
    #[serde(default, skip_serializing_if = "is_default_offset_base")]
    pub base: OffsetBase,
}

/// Field positioning override: absolute from struct/slice start, signed relative delta, or
/// dynamic jump from an earlier integer field.
#[derive(Debug, Clone)]
pub enum OffsetSpec {
    Absolute(u64),
    Relative(i64),
    FromField(OffsetFromField),
}

impl Serialize for OffsetSpec {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Absolute(v) => serializer.serialize_u64(*v),
            Self::Relative(d) => {
                let s = if *d >= 0 { format!("+{}", d) } else { format!("{}", d) };
                serializer.serialize_str(&s)
            }
            Self::FromField(ff) => ff.serialize(serializer),
        }
    }
}

struct OffsetSpecVisitor;

impl<'de> Visitor<'de> for OffsetSpecVisitor {
    type Value = OffsetSpec;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a non-negative offset integer, '0xHEX'/'±delta' string, or { from_field, add?, base? } object")
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(OffsetSpec::Absolute(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        u64::try_from(v)
            .map(OffsetSpec::Absolute)
            .map_err(|_| de::Error::custom("numeric offset must be non-negative; use string \"-N\" for relative backward jump"))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        let trimmed = v.trim();
        if trimmed.starts_with('+') || trimmed.starts_with('-') {
            let delta = parse_int_lit_str(trimmed).map_err(de::Error::custom)?;
            let delta_i64 = i64::try_from(delta)
                .map_err(|_| de::Error::custom(format!("relative offset '{}' out of i64 range", v)))?;
            return Ok(OffsetSpec::Relative(delta_i64));
        }
        let abs = parse_int_lit_str(trimmed).map_err(de::Error::custom)?;
        let abs_u64 = u64::try_from(abs)
            .map_err(|_| de::Error::custom(format!("absolute offset '{}' out of u64 range", v)))?;
        Ok(OffsetSpec::Absolute(abs_u64))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let obj = OffsetFromField::deserialize(de::value::MapAccessDeserializer::new(map))?;
        Ok(OffsetSpec::FromField(obj))
    }
}

impl<'de> Deserialize<'de> for OffsetSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OffsetSpecVisitor)
    }
}

/// Conditional operator for `when`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    BitSet,
    BitClear,
    In,
}

/// Single integer or list of integers for `when.value`.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ConditionValue {
    Single(IntLit),
    List(Vec<IntLit>),
}

struct ConditionValueVisitor;

impl<'de> Visitor<'de> for ConditionValueVisitor {
    type Value = ConditionValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an integer, decimal/0xHEX string, or array of integers/strings")
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        Ok(ConditionValue::Single(IntLit(i128::from(v))))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        Ok(ConditionValue::Single(IntLit(i128::from(v))))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        parse_int_lit_str(v)
            .map(|n| ConditionValue::Single(IntLit(n)))
            .map_err(de::Error::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<IntLit>()? {
            if items.len() >= MAX_WHEN_IN_VALUES {
                return Err(de::Error::custom(format!(
                    "when.value list exceeds maximum length ({})",
                    MAX_WHEN_IN_VALUES
                )));
            }
            items.push(item);
        }
        Ok(ConditionValue::List(items))
    }
}

impl<'de> Deserialize<'de> for ConditionValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ConditionValueVisitor)
    }
}

/// Conditional inclusion predicate evaluated against previously decoded lexical-scope integers.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WhenSpec {
    pub field: String,
    pub op: ConditionOp,
    pub value: ConditionValue,
}

/// Typed display formatter for scalar and fixed-byte fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayFormat {
    #[default]
    Auto,
    Dec,
    Hex,
    Bin,
    Oct,
    Ipv4,
    Ipv6,
    UnixTs,
    Ascii,
}

/// Parsed field kind and optional explicit endianness encoded in a type alias (e.g. `u32be`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Bytes,
    Ascii,
    Utf8,
    Cstr,
    Utf16Le,
    Utf16Be,
    Padding,
    Struct,
    Array,
}

impl BaseType {
    pub fn parse_with_endian(raw: &str) -> Option<(Self, Option<Endian>)> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "u8" => Some((Self::U8, None)),
            "i8" => Some((Self::I8, None)),
            "u16" => Some((Self::U16, None)),
            "u16le" => Some((Self::U16, Some(Endian::Le))),
            "u16be" => Some((Self::U16, Some(Endian::Be))),
            "i16" => Some((Self::I16, None)),
            "i16le" => Some((Self::I16, Some(Endian::Le))),
            "i16be" => Some((Self::I16, Some(Endian::Be))),
            "u32" => Some((Self::U32, None)),
            "u32le" => Some((Self::U32, Some(Endian::Le))),
            "u32be" => Some((Self::U32, Some(Endian::Be))),
            "i32" => Some((Self::I32, None)),
            "i32le" => Some((Self::I32, Some(Endian::Le))),
            "i32be" => Some((Self::I32, Some(Endian::Be))),
            "u64" => Some((Self::U64, None)),
            "u64le" => Some((Self::U64, Some(Endian::Le))),
            "u64be" => Some((Self::U64, Some(Endian::Be))),
            "i64" => Some((Self::I64, None)),
            "i64le" => Some((Self::I64, Some(Endian::Le))),
            "i64be" => Some((Self::I64, Some(Endian::Be))),
            "f32" => Some((Self::F32, None)),
            "f32le" => Some((Self::F32, Some(Endian::Le))),
            "f32be" => Some((Self::F32, Some(Endian::Be))),
            "f64" => Some((Self::F64, None)),
            "f64le" => Some((Self::F64, Some(Endian::Le))),
            "f64be" => Some((Self::F64, Some(Endian::Be))),
            "bytes" => Some((Self::Bytes, None)),
            "ascii" => Some((Self::Ascii, None)),
            "utf8" => Some((Self::Utf8, None)),
            "cstr" => Some((Self::Cstr, None)),
            "utf16le" => Some((Self::Utf16Le, None)),
            "utf16be" => Some((Self::Utf16Be, None)),
            "padding" | "skip" => Some((Self::Padding, None)),
            "struct" => Some((Self::Struct, None)),
            "array" => Some((Self::Array, None)),
            _ => None,
        }
    }

    pub const fn is_int(self) -> bool {
        matches!(
            self,
            Self::U8 | Self::I8 | Self::U16 | Self::I16 | Self::U32 | Self::I32 | Self::U64 | Self::I64
        )
    }

    pub const fn is_unsigned_int(self) -> bool {
        matches!(self, Self::U8 | Self::U16 | Self::U32 | Self::U64)
    }

    pub const fn int_bits(self) -> Option<u8> {
        match self {
            Self::U8 | Self::I8 => Some(8),
            Self::U16 | Self::I16 => Some(16),
            Self::U32 | Self::I32 => Some(32),
            Self::U64 | Self::I64 => Some(64),
            _ => None,
        }
    }

    pub const fn int_bounds(self) -> Option<(i128, i128)> {
        match self {
            Self::U8 => Some((0, u8::MAX as i128)),
            Self::I8 => Some((i8::MIN as i128, i8::MAX as i128)),
            Self::U16 => Some((0, u16::MAX as i128)),
            Self::I16 => Some((i16::MIN as i128, i16::MAX as i128)),
            Self::U32 => Some((0, u32::MAX as i128)),
            Self::I32 => Some((i32::MIN as i128, i32::MAX as i128)),
            Self::U64 => Some((0, u64::MAX as i128)),
            Self::I64 => Some((i64::MIN as i128, i64::MAX as i128)),
            _ => None,
        }
    }

    pub const fn is_scalar(self) -> bool {
        self.is_int() || matches!(self, Self::F32 | Self::F64)
    }

    pub const fn is_fixed_len_counted(self) -> bool {
        matches!(self, Self::Bytes | Self::Ascii | Self::Utf8 | Self::Padding)
    }

    pub const fn is_utf16(self) -> bool {
        matches!(self, Self::Utf16Le | Self::Utf16Be)
    }
}

/// Declarative specification of a single struct field (or array element).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endian: Option<Endian>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endian_switch: Option<EndianSwitch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_field: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub repeat_until_eof: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<usize>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub null_terminated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub trim_nul: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub struct_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<FieldSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<Box<FieldSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<OffsetSpec>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub restore_cursor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<WhenSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_bits: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "is_default_display")]
    pub display: DisplayFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<String>,
}

const RADIX_DEC: u32 = 10;

fn check_schema_nesting_depth(src: &str) -> Result<(), String> {
    let mut depth = 0usize;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in src.chars() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '{' | '[' => {
                depth += 1;
                if depth > MAX_SCHEMA_NESTING_DEPTH {
                    return Err(format!(
                        "schema container nesting exceeds limit ({})",
                        MAX_SCHEMA_NESTING_DEPTH
                    ));
                }
            }
            '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// Parses a `StructSchema` from either a JSON string or a TOML string (stripping UTF-8 BOM).
pub fn parse_schema_str(raw: &str) -> Result<StructSchema, String> {
    if raw.len() > MAX_SCHEMA_BYTES {
        return Err(format!(
            "schema size ({} bytes) exceeds maximum limit of {} bytes",
            raw.len(),
            MAX_SCHEMA_BYTES
        ));
    }
    let stripped = raw.strip_prefix(UTF8_BOM).unwrap_or(raw).trim();
    if stripped.is_empty() {
        return Err("schema string cannot be empty".to_string());
    }
    check_schema_nesting_depth(stripped)?;
    if stripped.starts_with('{') {
        serde_json::from_str::<StructSchema>(stripped)
            .map_err(|e| format!("invalid JSON schema: {}", e))
    } else {
        check_toml_dotted_depth(stripped)?;
        toml::from_str::<StructSchema>(stripped)
            .map_err(|e| format!("invalid TOML schema: {}", e))
    }
}

fn check_toml_dotted_depth(src: &str) -> Result<(), String> {
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key_part = if let Some((lhs, _)) = trimmed.split_once('=') {
            lhs
        } else if trimmed.starts_with('[') {
            trimmed
        } else {
            continue;
        };
        let dots = key_part.bytes().filter(|&b| b == b'.').count();
        if dots > MAX_SCHEMA_NESTING_DEPTH {
            return Err(format!(
                "TOML key nesting ({}) exceeds limit ({})",
                dots, MAX_SCHEMA_NESTING_DEPTH
            ));
        }
    }
    Ok(())
}

/// Parses a `StructSchema` from an already-parsed JSON object value (with byte-size guard).
pub fn parse_schema_json_value(val: &serde_json::Value) -> Result<StructSchema, String> {
    if !val.is_object() {
        return Err("schema must be a JSON object or a JSON/TOML string".to_string());
    }
    let serialized = serde_json::to_string(val)
        .map_err(|e| format!("failed to inspect schema object: {}", e))?;
    if serialized.len() > MAX_SCHEMA_BYTES {
        return Err(format!(
            "schema object size ({} bytes) exceeds maximum limit of {} bytes",
            serialized.len(),
            MAX_SCHEMA_BYTES
        ));
    }
    check_schema_nesting_depth(&serialized)?;
    serde_json::from_str::<StructSchema>(&serialized)
        .map_err(|e| format!("invalid JSON schema object: {}", e))
}

/// Parses a hex string (optional ASCII whitespace) into raw bytes.
pub fn parse_hex_bytes(raw: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let compact: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.is_empty()
        || !compact.len().is_multiple_of(2)
        || !compact.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("invalid hex byte string (must be non-empty even ASCII hex digits)".to_string());
    }
    let byte_len = compact.len() / 2;
    if byte_len > max_bytes {
        return Err(format!(
            "hex byte literal length ({} bytes) exceeds limit ({} bytes)",
            byte_len, max_bytes
        ));
    }
    let mut out = Vec::with_capacity(byte_len);
    for pair in compact.as_bytes().as_chunks::<2>().0 {
        let pair_str = std::str::from_utf8(pair).map_err(|_| "invalid UTF-8 in hex literal".to_string())?;
        let byte = u8::from_str_radix(pair_str, RADIX_HEX)
            .map_err(|_| "invalid hex byte literal".to_string())?;
        out.push(byte);
    }
    Ok(out)
}
