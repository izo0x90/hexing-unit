//! Embedded starter binary struct templates and format-specific magic matchers.
//! Single source of truth: every template is defined in canonical `StructSchema` JSON,
//! validated at load time, and shared by both the TUI/MCP viewport and `list_templates`/`apply_schema`.

use std::sync::OnceLock;

use crate::schema::{StructSchema, parse_hex_bytes, parse_schema_str};
use crate::validate::validate_schema;

const MAX_MAGIC_BYTES: usize = 64;
const PE_DOS_HEADER_LEN: usize = 0x40;
const PE_MIN_LFANEW: u32 = 4;
const PNG_IHDR_LEN: u32 = 13;
const PNG_GAMA_LEN: u32 = 4;
const PNG_CHRM_LEN: u32 = 32;
const PNG_SRGB_LEN: u32 = 1;
const PNG_PHYS_LEN: u32 = 9;
const PNG_TIME_LEN: u32 = 7;
const PNG_PLTE_MAX_LEN: u32 = 768;
const PNG_PLTE_MOD: u32 = 3;
const PE_LFANEW_OFF: usize = 0x3C;
const PE_SIG_LEN: usize = 4;
const U32_BYTES: usize = 4;
const PNG_CHUNK_MIN_LEN: usize = 12;
const PNG_CHUNK_TYPE_OFF: usize = 4;
const PNG_CHUNK_TYPE_END: usize = 8;
const PNG_MAX_CHUNK_LEN: u32 = 0x7FFF_FFFF;

const KNOWN_PNG_CHUNKS: &[[u8; 4]] = &[
    *b"IHDR", *b"PLTE", *b"IDAT", *b"IEND", *b"tEXt", *b"zTXt", *b"iTXt", *b"gAMA", *b"cHRM",
    *b"sRGB", *b"iCCP", *b"pHYs", *b"tIME", *b"tRNS", *b"bKGD", *b"eXIf",
];

#[derive(Debug, Clone, Copy)]
enum MatchStrategy {
    MagicAnywhere,
    PeDosAndNt,
    PngChunkNonZero,
    ManualOnly,
}

struct RawTemplateDef {
    id: &'static str,
    magic_hex: &'static str,
    strategy: MatchStrategy,
    schema_json: &'static str,
}

/// Compiled, validated starter template cached once for the lifetime of the plugin.
#[derive(Debug, Clone)]
pub struct BuiltinTemplate {
    pub id: &'static str,
    pub magic_hex: &'static str,
    pub magic_offset: usize,
    pub magic_bytes: Vec<u8>,
    pub schema: StructSchema,
    pub compact_json: String,
    pub field_count: usize,
    strategy: MatchStrategy,
}

impl BuiltinTemplate {
    /// Returns true if this template matches `bytes` at `slice_offset`.
    pub fn matches_slice(&self, bytes: &[u8], slice_offset: u64) -> bool {
        match self.strategy {
            MatchStrategy::ManualOnly => false,
            MatchStrategy::MagicAnywhere => {
                matches_magic(bytes, self.magic_offset, &self.magic_bytes)
            }
            MatchStrategy::PeDosAndNt => slice_offset == 0 && matches_pe_header(bytes),
            MatchStrategy::PngChunkNonZero => slice_offset > 0 && matches_png_chunk(bytes),
        }
    }
}

fn matches_magic(bytes: &[u8], offset: usize, magic: &[u8]) -> bool {
    if magic.is_empty() {
        return false;
    }
    let Some(end) = offset.checked_add(magic.len()) else {
        return false;
    };
    bytes.get(offset..end) == Some(magic)
}

fn matches_pe_header(bytes: &[u8]) -> bool {
    if bytes.len() < PE_DOS_HEADER_LEN || bytes.get(0..2) != Some(b"MZ".as_slice()) {
        return false;
    }
    let Some(raw) = bytes.get(PE_LFANEW_OFF..PE_DOS_HEADER_LEN) else {
        return false;
    };
    let Ok(arr) = <[u8; U32_BYTES]>::try_from(raw) else {
        return false;
    };
    let lfanew_u32 = u32::from_le_bytes(arr);
    if lfanew_u32 < PE_MIN_LFANEW || lfanew_u32 > i32::MAX as u32 {
        return false;
    }
    let Ok(e_lfanew) = usize::try_from(lfanew_u32) else {
        return false;
    };
    let Some(sig_end) = e_lfanew.checked_add(PE_SIG_LEN) else {
        return false;
    };
    bytes.get(e_lfanew..sig_end) == Some(b"PE\0\0".as_slice())
}

fn matches_png_chunk(bytes: &[u8]) -> bool {
    if bytes.len() < PNG_CHUNK_MIN_LEN {
        return false;
    }
    let Some(len_bytes) = bytes.get(0..U32_BYTES) else {
        return false;
    };
    let Ok(len_arr) = <[u8; U32_BYTES]>::try_from(len_bytes) else {
        return false;
    };
    let chunk_len = u32::from_be_bytes(len_arr);
    if chunk_len > PNG_MAX_CHUNK_LEN {
        return false;
    }
    let Some(kind) = bytes.get(PNG_CHUNK_TYPE_OFF..PNG_CHUNK_TYPE_END) else {
        return false;
    };
    if !KNOWN_PNG_CHUNKS.iter().any(|known| known.as_slice() == kind) {
        return false;
    }
    match kind {
        b"IHDR" => chunk_len == PNG_IHDR_LEN,
        b"IEND" => chunk_len == 0,
        b"gAMA" => chunk_len == PNG_GAMA_LEN,
        b"cHRM" => chunk_len == PNG_CHRM_LEN,
        b"sRGB" => chunk_len == PNG_SRGB_LEN,
        b"pHYs" => chunk_len == PNG_PHYS_LEN,
        b"tIME" => chunk_len == PNG_TIME_LEN,
        b"PLTE" => chunk_len > 0 && chunk_len <= PNG_PLTE_MAX_LEN && chunk_len.is_multiple_of(PNG_PLTE_MOD),
        _ => true,
    }
}

/// Returns all compiled built-in starter templates in deterministic priority order.
pub fn builtin_templates() -> &'static [BuiltinTemplate] {
    static CACHE: OnceLock<Vec<BuiltinTemplate>> = OnceLock::new();
    CACHE.get_or_init(compile_all_templates)
}

/// Looks up a built-in template by exact ID.
pub fn find_template(id: &str) -> Option<&'static BuiltinTemplate> {
    builtin_templates().iter().find(|t| t.id == id)
}

/// Returns the highest-priority auto-matching template for `bytes` at `slice_offset`, if any.
pub fn detect_template(bytes: &[u8], slice_offset: u64) -> Option<&'static BuiltinTemplate> {
    builtin_templates()
        .iter()
        .find(|t| t.matches_slice(bytes, slice_offset))
}

fn compile_all_templates() -> Vec<BuiltinTemplate> {
    let mut out = Vec::with_capacity(RAW_TEMPLATES.len());
    for raw in RAW_TEMPLATES {
        if let Ok(schema) = parse_schema_str(raw.schema_json) {
            let summary = validate_schema(&schema);
            if !summary.valid {
                continue;
            }
            let (magic_offset, magic_bytes) = match &schema.magic {
                Some(m) => {
                    let bytes = parse_hex_bytes(&m.hex, MAX_MAGIC_BYTES).unwrap_or_default();
                    let off = usize::try_from(m.offset).unwrap_or(0);
                    (off, bytes)
                }
                None => (0, Vec::new()),
            };
            let compact_json = serde_json::to_string(&schema).unwrap_or_default();
            out.push(BuiltinTemplate {
                id: raw.id,
                magic_hex: raw.magic_hex,
                magic_offset,
                magic_bytes,
                schema,
                compact_json,
                field_count: summary.total_fields,
                strategy: raw.strategy,
            });
        }
    }
    out
}

const RAW_TEMPLATES: &[RawTemplateDef] = &[
    RawTemplateDef {
        id: "sqlite_header",
        magic_hex: "53 51 4c 69 74 65 20 66 6f 72 6d 61 74 20 33 00",
        strategy: MatchStrategy::MagicAnywhere,
        schema_json: TEMPLATE_SQLITE_HEADER,
    },
    RawTemplateDef {
        id: "png_ihdr",
        magic_hex: "89 50 4e 47 0d 0a 1a 0a",
        strategy: MatchStrategy::MagicAnywhere,
        schema_json: TEMPLATE_PNG_IHDR,
    },
    RawTemplateDef {
        id: "zip_local_header",
        magic_hex: "50 4b 03 04",
        strategy: MatchStrategy::MagicAnywhere,
        schema_json: TEMPLATE_ZIP_LOCAL_HEADER,
    },
    RawTemplateDef {
        id: "elf64_header",
        magic_hex: "7f 45 4c 46 02",
        strategy: MatchStrategy::MagicAnywhere,
        schema_json: TEMPLATE_ELF64_HEADER,
    },
    RawTemplateDef {
        id: "pe_header",
        magic_hex: "4d 5a",
        strategy: MatchStrategy::PeDosAndNt,
        schema_json: TEMPLATE_PE_HEADER,
    },
    RawTemplateDef {
        id: "png_chunk",
        magic_hex: "",
        strategy: MatchStrategy::PngChunkNonZero,
        schema_json: TEMPLATE_PNG_CHUNK,
    },
    RawTemplateDef {
        id: "sqlite_btree_page",
        magic_hex: "",
        strategy: MatchStrategy::ManualOnly,
        schema_json: TEMPLATE_SQLITE_BTREE_PAGE,
    },
    RawTemplateDef {
        id: "tlv_stream",
        magic_hex: "",
        strategy: MatchStrategy::ManualOnly,
        schema_json: TEMPLATE_TLV_STREAM,
    },
];

const TEMPLATE_SQLITE_HEADER: &str = r#"{
  "name": "sqlite_header",
  "description": "SQLite 3 database 100-byte big-endian file header.",
  "endian": "be",
  "magic": { "offset": 0, "hex": "53 51 4c 69 74 65 20 66 6f 72 6d 61 74 20 33 00" },
  "enums": {
    "SqlitePageSize": {
      "1": "65536 (0x0001)",
      "512": "512",
      "1024": "1024",
      "2048": "2048",
      "4096": "4096",
      "8192": "8192",
      "16384": "16384",
      "32768": "32768"
    },
    "JournalFormat": { "1": "Legacy", "2": "WAL" },
    "SqliteEncoding": { "1": "UTF-8", "2": "UTF-16le", "3": "UTF-16be" }
  },
  "fields": [
    { "name": "magic", "type": "bytes", "count": 16, "expect": "53 51 4c 69 74 65 20 66 6f 72 6d 61 74 20 33 00" },
    { "name": "page_size", "type": "u16", "enum_ref": "SqlitePageSize" },
    { "name": "write_version", "type": "u8", "enum_ref": "JournalFormat" },
    { "name": "read_version", "type": "u8", "enum_ref": "JournalFormat" },
    { "name": "reserved_space", "type": "u8" },
    { "name": "max_payload_frac", "type": "u8", "expect": "64" },
    { "name": "min_payload_frac", "type": "u8", "expect": "32" },
    { "name": "leaf_payload_frac", "type": "u8", "expect": "32" },
    { "name": "file_change_counter", "type": "u32" },
    { "name": "database_size_pages", "type": "u32" },
    { "name": "first_freelist_page", "type": "u32" },
    { "name": "freelist_page_count", "type": "u32" },
    { "name": "schema_cookie", "type": "u32" },
    { "name": "schema_format", "type": "u32" },
    { "name": "default_page_cache_size", "type": "i32" },
    { "name": "largest_root_btree_page", "type": "u32" },
    { "name": "text_encoding", "type": "u32", "enum_ref": "SqliteEncoding" },
    { "name": "user_version", "type": "i32" },
    { "name": "incremental_vacuum", "type": "u32" },
    { "name": "application_id", "type": "u32", "display": "hex" },
    { "name": "reserved", "type": "padding", "count": 20 },
    { "name": "version_valid_for", "type": "u32" },
    { "name": "sqlite_version_number", "type": "u32" }
  ]
}"#;

const TEMPLATE_SQLITE_BTREE_PAGE: &str = r#"{
  "name": "sqlite_btree_page",
  "description": "SQLite 3 B-tree page header (Page 1 starts at offset 0x64 after DB header; cell_content_start=0 means 65536).",
  "endian": "be",
  "enums": {
    "BtreePageType": {
      "0x02": "InteriorIndex",
      "0x05": "InteriorTable",
      "0x0a": "LeafIndex",
      "0x0d": "LeafTable"
    }
  },
  "fields": [
    { "name": "page_type", "type": "u8", "display": "hex", "enum_ref": "BtreePageType" },
    { "name": "first_freeblock", "type": "u16", "display": "hex" },
    { "name": "cell_count", "type": "u16" },
    { "name": "cell_content_start", "type": "u16", "display": "hex" },
    { "name": "fragmented_free_bytes", "type": "u8" },
    {
      "name": "right_most_pointer",
      "type": "u32",
      "display": "hex",
      "when": { "field": "page_type", "op": "in", "value": [2, 5] }
    },
    {
      "name": "cell_pointers",
      "type": "array",
      "element_type": "u16",
      "count_field": "cell_count",
      "display": "hex"
    }
  ]
}"#;

const TEMPLATE_PNG_IHDR: &str = r#"{
  "name": "png_ihdr",
  "description": "PNG 8-byte signature followed by the 25-byte IHDR image header chunk.",
  "endian": "be",
  "magic": { "offset": 0, "hex": "89 50 4e 47 0d 0a 1a 0a" },
  "enums": {
    "PngColorType": {
      "0": "Grayscale",
      "2": "Truecolor",
      "3": "Indexed",
      "4": "GrayscaleAlpha",
      "6": "TruecolorAlpha"
    },
    "PngInterlace": { "0": "None", "1": "Adam7" }
  },
  "fields": [
    { "name": "signature", "type": "bytes", "count": 8, "expect": "89 50 4e 47 0d 0a 1a 0a" },
    { "name": "ihdr_length", "type": "u32", "expect": "13" },
    { "name": "chunk_type", "type": "ascii", "count": 4, "expect": "IHDR" },
    { "name": "width", "type": "u32" },
    { "name": "height", "type": "u32" },
    { "name": "bit_depth", "type": "u8" },
    { "name": "color_type", "type": "u8", "enum_ref": "PngColorType" },
    { "name": "compression", "type": "u8", "expect": "0" },
    { "name": "filter_method", "type": "u8", "expect": "0" },
    { "name": "interlace_method", "type": "u8", "enum_ref": "PngInterlace" },
    { "name": "crc32", "type": "u32", "display": "hex" }
  ]
}"#;

const TEMPLATE_PNG_CHUNK: &str = r#"{
  "name": "png_chunk",
  "description": "Generic PNG chunk (length, 4CC chunk_type, dynamic data payload, trailing crc32).",
  "endian": "be",
  "fields": [
    { "name": "length", "type": "u32" },
    { "name": "chunk_type", "type": "ascii", "count": 4 },
    { "name": "data", "type": "bytes", "count_field": "length" },
    { "name": "crc32", "type": "u32", "display": "hex" }
  ]
}"#;

const TEMPLATE_ZIP_LOCAL_HEADER: &str = r#"{
  "name": "zip_local_header",
  "description": "PKZIP local file header with compression enum, general-purpose bitflags, and dynamic filename/extra fields.",
  "endian": "le",
  "magic": { "offset": 0, "hex": "50 4b 03 04" },
  "enums": {
    "ZipCompression": {
      "0": "Stored",
      "8": "Deflate",
      "12": "BZip2",
      "14": "LZMA",
      "93": "Zstd"
    }
  },
  "bitflags": {
    "ZipFlags": {
      "0x0001": "ENCRYPTED",
      "0x0008": "DATA_DESCRIPTOR",
      "0x0040": "STRONG_ENCRYPT",
      "0x0800": "UTF8"
    }
  },
  "fields": [
    { "name": "signature", "type": "u32", "display": "hex", "expect": "0x04034b50" },
    { "name": "version_needed", "type": "u16" },
    { "name": "flags", "type": "u16", "flags_ref": "ZipFlags" },
    { "name": "compression", "type": "u16", "enum_ref": "ZipCompression" },
    { "name": "mod_time", "type": "u16", "display": "hex" },
    { "name": "mod_date", "type": "u16", "display": "hex" },
    { "name": "crc32", "type": "u32", "display": "hex" },
    { "name": "compressed_size", "type": "u32" },
    { "name": "uncompressed_size", "type": "u32" },
    { "name": "filename_len", "type": "u16" },
    { "name": "extra_len", "type": "u16" },
    { "name": "filename", "type": "utf8", "count_field": "filename_len" },
    { "name": "extra", "type": "bytes", "count_field": "extra_len" }
  ]
}"#;

const TEMPLATE_ELF64_HEADER: &str = r#"{
  "name": "elf64_header",
  "description": "64-byte ELF64 header with dynamic LE/BE endianness switched from e_ident[EI_DATA].",
  "endian": "le",
  "magic": { "offset": 0, "hex": "7f 45 4c 46 02" },
  "enums": {
    "ElfClass": { "1": "ELF32", "2": "ELF64" },
    "ElfData": { "1": "LSB (Little Endian)", "2": "MSB (Big Endian)" },
    "ElfOsAbi": { "0": "SystemV", "3": "Linux", "9": "FreeBSD" },
    "ElfType": { "0": "NONE", "1": "REL", "2": "EXEC", "3": "DYN", "4": "CORE" },
    "ElfMachine": {
      "3": "x86",
      "8": "MIPS",
      "21": "PPC64",
      "22": "S390",
      "40": "ARM",
      "43": "SPARCV9",
      "62": "x86_64",
      "183": "AArch64",
      "243": "RISC-V"
    }
  },
  "structs": {
    "Elf64Body": [
      { "name": "e_type", "type": "u16", "enum_ref": "ElfType" },
      { "name": "e_machine", "type": "u16", "enum_ref": "ElfMachine" },
      { "name": "e_version", "type": "u32" },
      { "name": "e_entry", "type": "u64", "display": "hex" },
      { "name": "e_phoff", "type": "u64", "display": "hex" },
      { "name": "e_shoff", "type": "u64", "display": "hex" },
      { "name": "e_flags", "type": "u32", "display": "hex" },
      { "name": "e_ehsize", "type": "u16" },
      { "name": "e_phentsize", "type": "u16" },
      { "name": "e_phnum", "type": "u16" },
      { "name": "e_shentsize", "type": "u16" },
      { "name": "e_shnum", "type": "u16" },
      { "name": "e_shstrndx", "type": "u16" }
    ]
  },
  "fields": [
    { "name": "ei_mag", "type": "bytes", "count": 4, "expect": "7f 45 4c 46" },
    { "name": "ei_class", "type": "u8", "expect": "2", "enum_ref": "ElfClass" },
    { "name": "ei_data", "type": "u8", "enum_ref": "ElfData" },
    { "name": "ei_version", "type": "u8", "expect": "1" },
    { "name": "ei_osabi", "type": "u8", "enum_ref": "ElfOsAbi" },
    { "name": "ei_abiversion", "type": "u8" },
    { "name": "ei_pad", "type": "padding", "count": 7 },
    {
      "name": "header",
      "type": "struct",
      "struct_ref": "Elf64Body",
      "endian_switch": { "field": "ei_data", "le": 1, "be": 2 }
    }
  ]
}"#;

const TEMPLATE_PE_HEADER: &str = r#"{
  "name": "pe_header",
  "description": "Windows PE/COFF header following DOS e_lfanew jump into COFF and conditional PE32/PE32+ Optional Header.",
  "endian": "le",
  "magic": { "offset": 0, "hex": "4d 5a" },
  "enums": {
    "PeMachine": {
      "0x014c": "I386",
      "0x8664": "AMD64",
      "0xaa64": "ARM64",
      "0x01c4": "ARMNT"
    },
    "PeOptMagic": { "0x0107": "ROM", "0x010b": "PE32", "0x020b": "PE32+" },
    "PeSubsystem": {
      "1": "Native",
      "2": "WindowsGui",
      "3": "WindowsCui",
      "10": "EfiApp"
    }
  },
  "bitflags": {
    "PeCharacteristics": {
      "0x0002": "EXECUTABLE_IMAGE",
      "0x0020": "LARGE_ADDRESS_AWARE",
      "0x0100": "32BIT_MACHINE",
      "0x2000": "DLL"
    }
  },
  "structs": {
    "PeNtHeaders": [
      { "name": "signature", "type": "bytes", "count": 4, "expect": "50 45 00 00" },
      { "name": "machine", "type": "u16", "display": "hex", "enum_ref": "PeMachine" },
      { "name": "number_of_sections", "type": "u16" },
      { "name": "time_date_stamp", "type": "u32", "display": "unix_ts" },
      { "name": "pointer_to_symbol_table", "type": "u32", "display": "hex" },
      { "name": "number_of_symbols", "type": "u32" },
      { "name": "size_of_optional_header", "type": "u16" },
      { "name": "characteristics", "type": "u16", "flags_ref": "PeCharacteristics" },
      {
        "name": "optional_header",
        "type": "struct",
        "when": { "field": "size_of_optional_header", "op": "ge", "value": 28 },
        "fields": [
          { "name": "opt_magic", "type": "u16", "display": "hex", "enum_ref": "PeOptMagic" },
          { "name": "major_linker_version", "type": "u8" },
          { "name": "minor_linker_version", "type": "u8" },
          { "name": "size_of_code", "type": "u32", "display": "hex" },
          { "name": "size_of_initialized_data", "type": "u32", "display": "hex" },
          { "name": "size_of_uninitialized_data", "type": "u32", "display": "hex" },
          { "name": "address_of_entry_point", "type": "u32", "display": "hex" },
          { "name": "base_of_code", "type": "u32", "display": "hex" },
          {
            "name": "pe32",
            "type": "struct",
            "when": { "field": "opt_magic", "op": "eq", "value": "0x010b" },
            "fields": [
              { "name": "base_of_data", "type": "u32", "display": "hex" },
              { "name": "image_base", "type": "u32", "display": "hex" }
            ]
          },
          {
            "name": "pe32plus",
            "type": "struct",
            "when": { "field": "opt_magic", "op": "eq", "value": "0x020b" },
            "fields": [
              { "name": "image_base", "type": "u64", "display": "hex" }
            ]
          },
          {
            "name": "windows",
            "type": "struct",
            "when": { "field": "opt_magic", "op": "in", "value": ["0x010b", "0x020b"] },
            "fields": [
              {
                "name": "nt",
                "type": "struct",
                "when": { "field": "size_of_optional_header", "op": "ge", "value": 70 },
                "fields": [
                  { "name": "section_alignment", "type": "u32", "display": "hex" },
                  { "name": "file_alignment", "type": "u32", "display": "hex" },
                  { "name": "os_and_image_versions", "type": "padding", "count": 16 },
                  { "name": "size_of_image", "type": "u32", "display": "hex" },
                  { "name": "size_of_headers", "type": "u32", "display": "hex" },
                  { "name": "checksum", "type": "u32", "display": "hex" },
                  { "name": "subsystem", "type": "u16", "enum_ref": "PeSubsystem" }
                ]
              }
            ]
          }
        ]
      }
    ]
  },
  "fields": [
    { "name": "e_magic", "type": "ascii", "count": 2, "expect": "MZ" },
    { "name": "dos_stub", "type": "padding", "count": 58 },
    { "name": "e_lfanew", "type": "u32", "display": "hex" },
    {
      "name": "nt_headers",
      "type": "struct",
      "struct_ref": "PeNtHeaders",
      "offset": { "from_field": "e_lfanew", "base": "slice_start" }
    }
  ]
}"#;

const TEMPLATE_TLV_STREAM: &str = r#"{
  "name": "tlv_stream",
  "description": "Generic big-endian u16 tag + u16 length + byte value stream repeating until EOF.",
  "endian": "be",
  "structs": {
    "TlvRecord": [
      { "name": "tag", "type": "u16", "display": "hex" },
      { "name": "length", "type": "u16" },
      { "name": "value", "type": "bytes", "count_field": "length" }
    ]
  },
  "fields": [
    {
      "name": "records",
      "type": "array",
      "struct_ref": "TlvRecord",
      "repeat_until_eof": true
    }
  ]
}"#;
