//! Bounded, phased header-first ELF, PE/COFF, Mach-O, and Unix archive parser
//! with graceful truncated-slice fallback, cumulative entropy budget, and O(1) name sanitization.

use goblin::elf::Elf;
use goblin::elf::header as elf_hdr;
use goblin::elf::program_header as elf_ph;
use goblin::elf::section_header as elf_sh;
use goblin::pe::PE;
use goblin::pe::characteristic as pe_char;
use goblin::pe::header as pe_hdr;
use goblin::pe::section_table as pe_sec;
use hexing_plugin_sdk::text::is_bidi_or_zero_width;
use serde::Serialize;

use crate::entropy::shannon_entropy;
use crate::macho_ar::{is_macho_magic, parse_archive_bounded, parse_macho_phased};

pub const MAX_SECTIONS: usize = 512;
pub const MAX_SEGMENTS: usize = 256;
pub const MAX_SYMBOLS: usize = 512;
pub const MAX_ARCHIVE_MEMBERS: usize = 256;
pub(crate) const MAX_NAME_LEN: usize = 128;

// Pre-validation header caps to reject hostile count bombs before invoking goblin parsers.
pub(crate) const MAX_ELF_PHNUM: usize = 1024;
pub(crate) const MAX_ELF_SHNUM: usize = 4096;
pub(crate) const MAX_PE_SECTIONS: usize = 512;

pub(crate) const ELF_MIN_HEADER_LEN: usize = 52;
pub(crate) const ELF_CLASS_OFFSET: usize = 4;
pub(crate) const ELF_DATA_OFFSET: usize = 5;
pub(crate) const ELF_CLASS_32: u8 = 1;
pub(crate) const ELF_CLASS_64: u8 = 2;
pub(crate) const ELF_DATA_LE: u8 = 1;
pub(crate) const ELF_DATA_BE: u8 = 2;
const ELF32_SHOFF_OFF: usize = 32;
const ELF32_PHNUM_OFF: usize = 44;
const ELF32_SHNUM_OFF: usize = 48;
const ELF32_SH0_SIZE_OFF: usize = 20;
const ELF64_SHOFF_OFF: usize = 40;
const ELF64_PHNUM_OFF: usize = 56;
const ELF64_SHNUM_OFF: usize = 60;
const ELF64_SH0_SIZE_OFF: usize = 32;
pub(crate) const ELF64_HEADER_LEN: usize = 64;
pub(crate) const ELF_DYNAMIC_BIND_NOW: u64 = 0x18;
pub(crate) const ELF_DYNAMIC_FLAGS: u64 = 0x1E;
pub(crate) const ELF_DYNAMIC_FLAGS_1: u64 = 0x6FFFFFFB;
pub(crate) const ELF_DF_BIND_NOW: u64 = 0x8;
pub(crate) const ELF_DF_1_NOW: u64 = 0x1;
pub(crate) const ELF_PT_GNU_STACK: u32 = 0x6474E551;
pub(crate) const ELF_PT_GNU_RELRO: u32 = 0x6474E552;

pub(crate) const PE_LFANEW_OFF: usize = 0x3C;
pub(crate) const PE_SIG_LEN: usize = 4;
pub(crate) const PE_COFF_LEN: usize = 20;
pub(crate) const PE_COFF_OPT_SIZE_OFF: usize = 16;
pub(crate) const PE_COFF_CHARS_OFF: usize = 18;
pub(crate) const PE_SEC_ENTRY_LEN: usize = 40;
pub(crate) const PE_OPT_MAGIC_32: u16 = 0x10B;
pub(crate) const PE_OPT_MAGIC_64: u16 = 0x20B;
pub(crate) const PE_DLLCHAR_DYNAMIC_BASE: u16 = 0x0040;
pub(crate) const PE_DLLCHAR_NX_COMPAT: u16 = 0x0100;
const PE_SEC_MEM_EXEC: u32 = 0x2000_0000;
const PE_SEC_MEM_READ: u32 = 0x4000_0000;
const PE_SEC_MEM_WRITE: u32 = 0x8000_0000;
pub(crate) const PE_SEC_CNT_UNINIT: u32 = 0x0000_0080;
const FULL_SECTION_ENTROPY_BYTES: usize = 8 * 1024 * 1024;
const VIEWPORT_SECTION_ENTROPY_SECTIONS: usize = 24;
const VIEWPORT_SECTION_ENTROPY_BYTES: usize = 512 * 1024;

pub(crate) const BIT_WIDTH_32: u8 = 32;
pub(crate) const BIT_WIDTH_64: u8 = 64;
pub(crate) const U32_LEN: usize = 4;
pub(crate) const U64_LEN: usize = 8;
pub(crate) const PERMS_LEN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseOptions {
    pub compute_section_entropy: bool,
    pub parse_symbols: bool,
    pub max_entropy_sections: usize,
    pub max_entropy_bytes: usize,
}

impl ParseOptions {
    pub const FULL: Self = Self {
        compute_section_entropy: true,
        parse_symbols: true,
        max_entropy_sections: MAX_SECTIONS,
        max_entropy_bytes: FULL_SECTION_ENTROPY_BYTES,
    };
    pub const VIEWPORT: Self = Self {
        compute_section_entropy: true,
        parse_symbols: true,
        max_entropy_sections: VIEWPORT_SECTION_ENTROPY_SECTIONS,
        max_entropy_bytes: VIEWPORT_SECTION_ENTROPY_BYTES,
    };
    pub const LAYOUT_ONLY: Self = Self {
        compute_section_entropy: false,
        parse_symbols: false,
        max_entropy_sections: 0,
        max_entropy_bytes: 0,
    };
    pub const INSPECT_SUMMARY: Self = Self {
        compute_section_entropy: false,
        parse_symbols: true,
        max_entropy_sections: 0,
        max_entropy_bytes: 0,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Elf,
    Pe,
    MachO,
    Archive,
    None,
}

impl ContainerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Elf => "elf",
            Self::Pe => "pe",
            Self::MachO => "macho",
            Self::Archive => "archive",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SectionEntry {
    pub name: String,
    pub file_offset: String,
    #[serde(skip)]
    pub file_offset_raw: u64,
    pub file_size: u64,
    pub va: String,
    #[serde(skip)]
    pub va_raw: u64,
    #[serde(skip)]
    pub rva_raw: u64,
    pub vsize: u64,
    pub perms: String,
    pub entropy: Option<f64>,
    #[serde(skip)]
    pub is_unbacked: bool,
    #[serde(skip)]
    pub is_alloc: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SegmentEntry {
    pub kind: String,
    pub file_offset: String,
    #[serde(skip)]
    pub file_offset_raw: u64,
    pub file_size: u64,
    pub va: String,
    #[serde(skip)]
    pub va_raw: u64,
    pub vsize: u64,
    pub perms: String,
}

#[derive(Debug, Clone)]
pub struct ContainerInfo {
    pub kind: ContainerKind,
    pub arch: Option<String>,
    pub bits: Option<u8>,
    pub endian: Option<&'static str>,
    pub file_type: Option<String>,
    pub entry_point: Option<String>,
    pub image_base: Option<u64>,
    pub pe_size_of_headers: Option<u64>,
    pub is_pie: Option<bool>,
    pub is_stripped: Option<bool>,
    pub interpreter: Option<String>,
    pub nx: Option<bool>,
    pub relro: Option<&'static str>,
    pub aslr: Option<bool>,
    pub sections: Vec<SectionEntry>,
    pub segments: Vec<SegmentEntry>,
    pub sections_truncated: bool,
    pub segments_truncated: bool,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
    pub imports_truncated: bool,
    pub exports_truncated: bool,
    pub archive_members: Vec<String>,
    pub parse_warning: Option<String>,
}

impl ContainerInfo {
    pub fn none() -> Self {
        Self {
            kind: ContainerKind::None,
            arch: None,
            bits: None,
            endian: None,
            file_type: None,
            entry_point: None,
            image_base: None,
            pe_size_of_headers: None,
            is_pie: None,
            is_stripped: None,
            interpreter: None,
            nx: None,
            relro: None,
            aslr: None,
            sections: Vec::new(),
            segments: Vec::new(),
            sections_truncated: false,
            segments_truncated: false,
            imports: Vec::new(),
            exports: Vec::new(),
            imports_truncated: false,
            exports_truncated: false,
            archive_members: Vec::new(),
            parse_warning: None,
        }
    }
}

/// Parses ELF, PE/COFF, Mach-O, or Unix `ar` metadata with full entropy and symbol options.
pub fn parse_container(bytes: &[u8]) -> ContainerInfo {
    parse_container_with_options(bytes, ParseOptions::FULL)
}

/// Parses container metadata with explicit options to skip unused section entropy or symbols.
pub fn parse_container_with_options(bytes: &[u8], opts: ParseOptions) -> ContainerInfo {
    let mut entropy_budget = bytes.len().saturating_mul(2);
    if bytes.starts_with(b"\x7FELF") {
        return parse_elf_phased(bytes, opts, &mut entropy_budget);
    }
    if bytes.starts_with(b"MZ") && pe_lfanew(bytes).is_some() {
        return parse_pe_phased(bytes, opts, &mut entropy_budget);
    }
    if is_macho_magic(bytes) {
        return parse_macho_phased(bytes, opts, &mut entropy_budget);
    }
    if bytes.starts_with(b"!<arch>\n") {
        return parse_archive_bounded(bytes);
    }
    ContainerInfo::none()
}

/// Truncates to `MAX_NAME_LEN` chars FIRST, then scrubs control/Bidi/tag chars in O(1) RAM.
pub(crate) fn sanitize_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_NAME_LEN));
    for ch in raw.chars().take(MAX_NAME_LEN) {
        if ch.is_control() || is_bidi_or_zero_width(ch) {
            out.push('.');
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn section_entropy_budgeted(
    bytes: &[u8],
    offset: u64,
    size: u64,
    is_unbacked: bool,
    budget: &mut usize,
) -> Option<f64> {
    if is_unbacked || size == 0 {
        return None;
    }
    let start = usize::try_from(offset).ok()?;
    let len = usize::try_from(size).ok()?;
    if len > *budget {
        return None;
    }
    let end = start.checked_add(len)?;
    let slice = bytes.get(start..end)?;
    *budget = budget.saturating_sub(len);
    Some(shannon_entropy(slice))
}

pub(crate) fn read_u16_endian(bytes: &[u8], off: usize, is_le: bool) -> Option<u16> {
    let s = bytes.get(off..off.checked_add(2)?)?;
    let arr = [s[0], s[1]];
    Some(if is_le {
        u16::from_le_bytes(arr)
    } else {
        u16::from_be_bytes(arr)
    })
}

pub(crate) fn read_u32_endian(bytes: &[u8], off: usize, is_le: bool) -> Option<u32> {
    let s = bytes.get(off..off.checked_add(U32_LEN)?)?;
    let arr: [u8; U32_LEN] = s.try_into().ok()?;
    Some(if is_le {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    })
}

pub(crate) fn read_u64_endian(bytes: &[u8], off: usize, is_le: bool) -> Option<u64> {
    let s = bytes.get(off..off.checked_add(U64_LEN)?)?;
    let arr: [u8; U64_LEN] = s.try_into().ok()?;
    Some(if is_le {
        u64::from_le_bytes(arr)
    } else {
        u64::from_be_bytes(arr)
    })
}

// ---------------------------------------------------------------------------
// ELF Phased Parser (Full + Header/ProgramHeader Fallback for Truncated Slices)
// ---------------------------------------------------------------------------

fn validate_elf_header_caps(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < ELF_MIN_HEADER_LEN {
        return Err("ELF header truncated (<52 bytes)".to_string());
    }
    let class = bytes[ELF_CLASS_OFFSET];
    let data = bytes[ELF_DATA_OFFSET];
    let is_le = match data {
        ELF_DATA_LE => true,
        ELF_DATA_BE => false,
        _ => return Err(format!("Unsupported ELF endianness byte 0x{:02x}", data)),
    };
    let (ph_off, sh_off, min_len, is_64) = match class {
        ELF_CLASS_32 => (ELF32_PHNUM_OFF, ELF32_SHNUM_OFF, ELF_MIN_HEADER_LEN, false),
        ELF_CLASS_64 => (ELF64_PHNUM_OFF, ELF64_SHNUM_OFF, ELF64_HEADER_LEN, true),
        _ => return Err(format!("Unsupported ELF class byte 0x{:02x}", class)),
    };
    if bytes.len() < min_len {
        return Err("ELF64 header truncated (<64 bytes)".to_string());
    }
    let phnum = read_u16_endian(bytes, ph_off, is_le).unwrap_or(0) as usize;
    let shnum = read_u16_endian(bytes, sh_off, is_le).unwrap_or(0) as usize;
    if phnum > MAX_ELF_PHNUM {
        return Err(format!("ELF e_phnum ({}) exceeds safety cap {}", phnum, MAX_ELF_PHNUM));
    }
    if shnum > MAX_ELF_SHNUM {
        return Err(format!("ELF e_shnum ({}) exceeds safety cap {}", shnum, MAX_ELF_SHNUM));
    }
    if shnum == 0 {
        check_elf_extended_shnum(bytes, is_64, is_le)?;
    }
    Ok(())
}

fn check_elf_extended_shnum(bytes: &[u8], is_64: bool, is_le: bool) -> Result<(), String> {
    let e_shoff = if is_64 {
        read_u64_endian(bytes, ELF64_SHOFF_OFF, is_le).unwrap_or(0)
    } else {
        u64::from(read_u32_endian(bytes, ELF32_SHOFF_OFF, is_le).unwrap_or(0))
    };
    if e_shoff == 0 {
        return Ok(());
    }
    let Ok(sh0_base) = usize::try_from(e_shoff) else {
        return Ok(());
    };
    let sh0_size = if is_64 {
        sh0_base
            .checked_add(ELF64_SH0_SIZE_OFF)
            .and_then(|o| read_u64_endian(bytes, o, is_le))
    } else {
        sh0_base
            .checked_add(ELF32_SH0_SIZE_OFF)
            .and_then(|o| read_u32_endian(bytes, o, is_le).map(u64::from))
    };
    if let Some(ext_shnum) = sh0_size
        && ext_shnum > MAX_ELF_SHNUM as u64
    {
        return Err(format!(
            "ELF extended shdr[0].sh_size ({}) exceeds safety cap {}",
            ext_shnum, MAX_ELF_SHNUM
        ));
    }
    Ok(())
}

fn parse_elf_phased(bytes: &[u8], opts: ParseOptions, budget: &mut usize) -> ContainerInfo {
    if let Err(msg) = validate_elf_header_caps(bytes) {
        let mut info = ContainerInfo::none();
        info.kind = ContainerKind::Elf;
        info.parse_warning = Some(msg);
        return info;
    }
    if let Ok(elf) = Elf::parse(bytes) {
        return build_elf_full(bytes, &elf, opts, budget);
    }
    parse_elf_truncated_fallback(bytes)
}

fn build_elf_full(
    bytes: &[u8],
    elf: &Elf<'_>,
    opts: ParseOptions,
    budget: &mut usize,
) -> ContainerInfo {
    let mut info = base_elf_from_header(&elf.header);
    info.is_stripped = Some(elf.syms.is_empty());
    info.interpreter = elf.interpreter.map(sanitize_name);
    let (segments, seg_trunc, nx, has_relro) = collect_elf_segments(&elf.program_headers);
    info.segments = segments;
    info.segments_truncated = seg_trunc;
    info.nx = nx;
    info.relro = Some(classify_elf_relro(has_relro, elf));
    populate_elf_sections(bytes, elf, opts, budget, &mut info);
    if opts.parse_symbols {
        populate_elf_symbols(elf, &mut info);
    }
    info
}

fn parse_elf_truncated_fallback(bytes: &[u8]) -> ContainerInfo {
    let Ok(header) = Elf::parse_header(bytes) else {
        let mut info = ContainerInfo::none();
        info.kind = ContainerKind::Elf;
        info.parse_warning = Some("Malformed or severely truncated ELF header".to_string());
        return info;
    };
    let mut info = base_elf_from_header(&header);
    let mut warn_parts = Vec::new();
    match (header.container(), header.endianness(), usize::try_from(header.e_phoff)) {
        (Ok(container), Ok(endian), Ok(phoff)) => {
            let ctx = goblin::container::Ctx::new(container, endian);
            if let Ok(phdrs) =
                elf_ph::ProgramHeader::parse(bytes, phoff, header.e_phnum as usize, ctx)
            {
                let (segments, seg_trunc, nx, has_relro) = collect_elf_segments(&phdrs);
                info.segments = segments;
                info.segments_truncated = seg_trunc;
                info.nx = nx;
                info.relro = Some(if has_relro { "partial_or_full" } else { "none" });
                info.interpreter = extract_elf_interp(bytes, &phdrs);
            } else {
                warn_parts.push("program headers truncated");
            }
        }
        _ => warn_parts.push("program headers out of range or unknown ELF container"),
    }
    warn_parts.push("section table/symbols lie beyond inspected slice; header + PT_LOAD parsed");
    info.parse_warning = Some(warn_parts.join("; "));
    info
}

fn base_elf_from_header(hdr: &elf_hdr::Header) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Elf;
    info.arch = Some(elf_machine_name(hdr.e_machine).to_string());
    info.bits = Some(if hdr.e_ident[ELF_CLASS_OFFSET] == ELF_CLASS_64 {
        BIT_WIDTH_64
    } else {
        BIT_WIDTH_32
    });
    info.endian = Some(if hdr.e_ident[ELF_DATA_OFFSET] == ELF_DATA_LE {
        "little"
    } else {
        "big"
    });
    info.file_type = Some(elf_type_name(hdr.e_type).to_string());
    info.entry_point = Some(format!("0x{:x}", hdr.e_entry));
    let is_pie = hdr.e_type == elf_hdr::ET_DYN;
    info.is_pie = Some(is_pie);
    info.aslr = Some(is_pie);
    info
}

fn collect_elf_segments(
    phdrs: &[elf_ph::ProgramHeader],
) -> (Vec<SegmentEntry>, bool, Option<bool>, bool) {
    let mut segments = Vec::with_capacity(phdrs.len().min(MAX_SEGMENTS));
    let mut truncated = false;
    let mut nx = None;
    let mut has_relro = false;
    for ph in phdrs {
        if ph.p_type == ELF_PT_GNU_STACK {
            nx = Some((ph.p_flags & elf_ph::PF_X) == 0);
        } else if ph.p_type == ELF_PT_GNU_RELRO {
            has_relro = true;
        }
        if segments.len() >= MAX_SEGMENTS {
            truncated = true;
            continue;
        }
        segments.push(SegmentEntry {
            kind: elf_pt_name(ph.p_type).to_string(),
            file_offset: format!("0x{:x}", ph.p_offset),
            file_offset_raw: ph.p_offset,
            file_size: ph.p_filesz,
            va: format!("0x{:x}", ph.p_vaddr),
            va_raw: ph.p_vaddr,
            vsize: ph.p_memsz,
            perms: elf_ph_perms(ph.p_flags),
        });
    }
    (segments, truncated, nx, has_relro)
}

fn extract_elf_interp(bytes: &[u8], phdrs: &[elf_ph::ProgramHeader]) -> Option<String> {
    let ph = phdrs.iter().find(|p| p.p_type == elf_ph::PT_INTERP)?;
    let start = usize::try_from(ph.p_offset).ok()?;
    let len = usize::try_from(ph.p_filesz).ok()?.min(MAX_NAME_LEN);
    let raw = bytes.get(start..start.checked_add(len)?)?;
    let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
    Some(sanitize_name(&String::from_utf8_lossy(trimmed)))
}

fn classify_elf_relro(has_relro: bool, elf: &Elf<'_>) -> &'static str {
    if !has_relro {
        return "none";
    }
    let bind_now = elf.dynamic.as_ref().is_some_and(|dyn_sec| {
        dyn_sec.dyns.iter().any(|d| {
            d.d_tag == ELF_DYNAMIC_BIND_NOW
                || (d.d_tag == ELF_DYNAMIC_FLAGS && (d.d_val & ELF_DF_BIND_NOW) != 0)
                || (d.d_tag == ELF_DYNAMIC_FLAGS_1 && (d.d_val & ELF_DF_1_NOW) != 0)
        })
    });
    if bind_now { "full" } else { "partial" }
}

fn populate_elf_sections(
    bytes: &[u8],
    elf: &Elf<'_>,
    opts: ParseOptions,
    budget: &mut usize,
    info: &mut ContainerInfo,
) {
    for sh in &elf.section_headers {
        if sh.sh_type == elf_sh::SHT_NULL {
            continue;
        }
        if info.sections.len() >= MAX_SECTIONS {
            info.sections_truncated = true;
            break;
        }
        let name = elf
            .shdr_strtab
            .get_at(sh.sh_name)
            .map(sanitize_name)
            .unwrap_or_else(|| "<unnamed>".to_string());
        let is_unbacked = sh.sh_type == elf_sh::SHT_NOBITS;
        let is_alloc = (sh.sh_flags & u64::from(elf_sh::SHF_ALLOC)) != 0;
        let file_size = if is_unbacked { 0 } else { sh.sh_size };
        let entropy = if opts.compute_section_entropy {
            section_entropy_budgeted(bytes, sh.sh_offset, file_size, is_unbacked, budget)
        } else {
            None
        };
        info.sections.push(SectionEntry {
            name,
            file_offset: format!("0x{:x}", sh.sh_offset),
            file_offset_raw: sh.sh_offset,
            file_size,
            va: format!("0x{:x}", sh.sh_addr),
            va_raw: sh.sh_addr,
            rva_raw: 0,
            vsize: sh.sh_size,
            perms: elf_sh_perms(sh.sh_flags),
            entropy,
            is_unbacked,
            is_alloc,
        });
    }
}

fn populate_elf_symbols(elf: &Elf<'_>, info: &mut ContainerInfo) {
    for sym in &elf.dynsyms {
        if info.imports_truncated && info.exports_truncated {
            break;
        }
        let Some(raw) = elf.dynstrtab.get_at(sym.st_name) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        if sym.is_import() {
            if info.imports.len() >= MAX_SYMBOLS {
                info.imports_truncated = true;
            } else {
                info.imports.push(sanitize_name(raw));
            }
        } else if sym.st_shndx != elf_sh::SHN_UNDEF as usize && sym.st_bind() != 0 {
            if info.exports.len() >= MAX_SYMBOLS {
                info.exports_truncated = true;
            } else {
                info.exports.push(sanitize_name(raw));
            }
        }
    }
}

pub(crate) fn elf_machine_name(machine: u16) -> &'static str {
    match machine {
        elf_hdr::EM_386 => "x86",
        elf_hdr::EM_X86_64 => "x86_64",
        elf_hdr::EM_ARM => "arm",
        elf_hdr::EM_AARCH64 => "aarch64",
        elf_hdr::EM_RISCV => "riscv",
        elf_hdr::EM_MIPS => "mips",
        elf_hdr::EM_PPC => "ppc",
        elf_hdr::EM_PPC64 => "ppc64",
        elf_hdr::EM_S390 => "s390x",
        _ => "unknown",
    }
}

pub(crate) fn elf_type_name(et: u16) -> &'static str {
    match et {
        elf_hdr::ET_REL => "ET_REL (relocatable)",
        elf_hdr::ET_EXEC => "ET_EXEC (executable)",
        elf_hdr::ET_DYN => "ET_DYN (PIE/shared)",
        elf_hdr::ET_CORE => "ET_CORE (core)",
        _ => "ET_OTHER",
    }
}

pub(crate) fn elf_pt_name(pt: u32) -> &'static str {
    match pt {
        elf_ph::PT_LOAD => "PT_LOAD",
        elf_ph::PT_DYNAMIC => "PT_DYNAMIC",
        elf_ph::PT_INTERP => "PT_INTERP",
        elf_ph::PT_NOTE => "PT_NOTE",
        elf_ph::PT_PHDR => "PT_PHDR",
        elf_ph::PT_TLS => "PT_TLS",
        ELF_PT_GNU_STACK => "PT_GNU_STACK",
        ELF_PT_GNU_RELRO => "PT_GNU_RELRO",
        _ => "PT_OTHER",
    }
}

pub(crate) fn elf_ph_perms(flags: u32) -> String {
    let mut s = String::with_capacity(PERMS_LEN);
    s.push(if (flags & elf_ph::PF_R) != 0 { 'R' } else { '-' });
    s.push(if (flags & elf_ph::PF_W) != 0 { 'W' } else { '-' });
    s.push(if (flags & elf_ph::PF_X) != 0 { 'X' } else { '-' });
    s
}

fn elf_sh_perms(flags: u64) -> String {
    let mut s = String::with_capacity(PERMS_LEN);
    s.push(if (flags & u64::from(elf_sh::SHF_ALLOC)) != 0 { 'R' } else { '-' });
    s.push(if (flags & u64::from(elf_sh::SHF_WRITE)) != 0 { 'W' } else { '-' });
    s.push(if (flags & u64::from(elf_sh::SHF_EXECINSTR)) != 0 { 'X' } else { '-' });
    s
}

// ---------------------------------------------------------------------------
// PE/COFF Phased Parser (Full + Header/SectionTable Fallback)
// ---------------------------------------------------------------------------

fn pe_lfanew(bytes: &[u8]) -> Option<usize> {
    let lfanew = read_u32_endian(bytes, PE_LFANEW_OFF, true)? as usize;
    let sig = bytes.get(lfanew..lfanew.checked_add(PE_SIG_LEN)?)?;
    if sig == b"PE\0\0" { Some(lfanew) } else { None }
}

fn parse_pe_phased(bytes: &[u8], opts: ParseOptions, budget: &mut usize) -> ContainerInfo {
    let Some(lfanew) = pe_lfanew(bytes) else {
        return ContainerInfo::none();
    };
    let coff_off = lfanew.saturating_add(PE_SIG_LEN);
    let num_sec = read_u16_endian(bytes, coff_off.saturating_add(2), true).unwrap_or(0) as usize;
    if num_sec > MAX_PE_SECTIONS {
        let mut info = ContainerInfo::none();
        info.kind = ContainerKind::Pe;
        info.parse_warning = Some(format!(
            "PE NumberOfSections ({}) exceeds safety cap {}",
            num_sec, MAX_PE_SECTIONS
        ));
        return info;
    }
    if let Ok(pe) = PE::parse(bytes) {
        return build_pe_full(bytes, &pe, opts, budget);
    }
    parse_pe_truncated_fallback(bytes, lfanew, opts, budget)
}

fn build_pe_full(
    bytes: &[u8],
    pe: &PE<'_>,
    opts: ParseOptions,
    budget: &mut usize,
) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Pe;
    let coff = &pe.header.coff_header;
    info.arch = Some(pe_machine_name(coff.machine).to_string());
    info.bits = Some(if pe.is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    info.endian = Some("little");
    info.file_type = Some(if pe.is_lib {
        "PE DLL".to_string()
    } else {
        "PE Executable".to_string()
    });
    info.image_base = Some(pe.image_base);
    info.entry_point = pe
        .image_base
        .checked_add(pe.entry as u64)
        .map(|va| format!("0x{:x}", va));
    if let Some(opt) = pe.header.optional_header {
        info.pe_size_of_headers = Some(u64::from(opt.windows_fields.size_of_headers));
        let dll = opt.windows_fields.dll_characteristics;
        info.aslr = Some((dll & PE_DLLCHAR_DYNAMIC_BASE) != 0);
        info.nx = Some((dll & PE_DLLCHAR_NX_COMPAT) != 0);
        info.is_pie = info.aslr;
    }
    populate_pe_sections(bytes, &pe.sections, pe.image_base, opts, budget, &mut info);
    if opts.parse_symbols {
        populate_pe_symbols(pe, &mut info);
    }
    info
}

fn parse_pe_truncated_fallback(
    bytes: &[u8],
    lfanew: usize,
    opts: ParseOptions,
    budget: &mut usize,
) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Pe;
    let coff_off = lfanew.saturating_add(PE_SIG_LEN);
    if bytes.len() < coff_off.saturating_add(PE_COFF_LEN) {
        info.parse_warning = Some("PE COFF header truncated".to_string());
        return info;
    }
    let machine = read_u16_endian(bytes, coff_off, true).unwrap_or(0);
    let num_sec = read_u16_endian(bytes, coff_off.saturating_add(2), true).unwrap_or(0) as usize;
    let opt_size =
        read_u16_endian(bytes, coff_off.saturating_add(PE_COFF_OPT_SIZE_OFF), true).unwrap_or(0)
            as usize;
    let chars =
        read_u16_endian(bytes, coff_off.saturating_add(PE_COFF_CHARS_OFF), true).unwrap_or(0);
    info.arch = Some(pe_machine_name(machine).to_string());
    info.endian = Some("little");
    info.file_type = Some(if (chars & pe_char::IMAGE_FILE_DLL) != 0 {
        "PE DLL".to_string()
    } else {
        "PE Executable".to_string()
    });
    let opt_off = coff_off.saturating_add(PE_COFF_LEN);
    let (img_base_opt, entry_rva_opt) =
        parse_pe_optional_fallback(bytes, opt_off, opt_size, &mut info);
    info.image_base = img_base_opt;
    if let (Some(base), Some(rva)) = (img_base_opt, entry_rva_opt) {
        info.entry_point = base.checked_add(rva).map(|va| format!("0x{:x}", va));
    }
    let sec_off = opt_off.saturating_add(opt_size);
    parse_pe_sections_fallback(
        bytes,
        sec_off,
        num_sec,
        img_base_opt.unwrap_or(0),
        opts,
        budget,
        &mut info,
    );
    info.parse_warning = Some(
        "PE body truncated beyond inspected slice; parsed COFF/Optional header + section table"
            .to_string(),
    );
    info
}

fn parse_pe_optional_fallback(
    bytes: &[u8],
    opt_off: usize,
    opt_size: usize,
    info: &mut ContainerInfo,
) -> (Option<u64>, Option<u64>) {
    const OPT_ENTRY_OFF: usize = 16;
    const OPT32_IMGBASE_OFF: usize = 28;
    const OPT64_IMGBASE_OFF: usize = 24;
    const OPT_HDRSZ_OFF: usize = 60;
    const OPT_DLLCHAR_OFF: usize = 70;
    if opt_size < 2 {
        return (None, None);
    }
    let Some(magic) = read_u16_endian(bytes, opt_off, true) else {
        return (None, None);
    };
    if magic != PE_OPT_MAGIC_32 && magic != PE_OPT_MAGIC_64 {
        return (None, None);
    }
    let is_64 = magic == PE_OPT_MAGIC_64;
    info.bits = Some(if is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    let entry_rva = if opt_size >= OPT_ENTRY_OFF + U32_LEN {
        read_u32_endian(bytes, opt_off.saturating_add(OPT_ENTRY_OFF), true).map(u64::from)
    } else {
        None
    };
    let img_base = if is_64 && opt_size >= OPT64_IMGBASE_OFF + U64_LEN {
        read_u64_endian(bytes, opt_off.saturating_add(OPT64_IMGBASE_OFF), true)
    } else if !is_64 && opt_size >= OPT32_IMGBASE_OFF + U32_LEN {
        read_u32_endian(bytes, opt_off.saturating_add(OPT32_IMGBASE_OFF), true).map(u64::from)
    } else {
        None
    };
    if opt_size >= OPT_HDRSZ_OFF + U32_LEN {
        info.pe_size_of_headers =
            read_u32_endian(bytes, opt_off.saturating_add(OPT_HDRSZ_OFF), true).map(u64::from);
    }
    if opt_size >= OPT_DLLCHAR_OFF + 2
        && let Some(dll) = read_u16_endian(bytes, opt_off.saturating_add(OPT_DLLCHAR_OFF), true)
    {
        info.aslr = Some((dll & PE_DLLCHAR_DYNAMIC_BASE) != 0);
        info.nx = Some((dll & PE_DLLCHAR_NX_COMPAT) != 0);
        info.is_pie = info.aslr;
    }
    (img_base, entry_rva)
}

#[allow(clippy::too_many_arguments)]
fn parse_pe_sections_fallback(
    bytes: &[u8],
    sec_off: usize,
    num_sec: usize,
    img_base: u64,
    opts: ParseOptions,
    budget: &mut usize,
    info: &mut ContainerInfo,
) {
    const NAME_LEN: usize = 8;
    const VSIZE_OFF: usize = 8;
    const VADDR_OFF: usize = 12;
    const RAW_SZ_OFF: usize = 16;
    const RAW_PTR_OFF: usize = 20;
    const CHARS_OFF: usize = 36;
    for i in 0..num_sec.min(MAX_SECTIONS) {
        let base = sec_off.saturating_add(i.saturating_mul(PE_SEC_ENTRY_LEN));
        let Some(entry) = bytes.get(base..base.saturating_add(PE_SEC_ENTRY_LEN)) else {
            info.sections_truncated = true;
            break;
        };
        let raw_name = entry[..NAME_LEN].split(|&b| b == 0).next().unwrap_or(&[]);
        let name = sanitize_name(&String::from_utf8_lossy(raw_name));
        let vsize = u64::from(read_u32_endian(entry, VSIZE_OFF, true).unwrap_or(0));
        let rva = u64::from(read_u32_endian(entry, VADDR_OFF, true).unwrap_or(0));
        let file_size = u64::from(read_u32_endian(entry, RAW_SZ_OFF, true).unwrap_or(0));
        let file_off = u64::from(read_u32_endian(entry, RAW_PTR_OFF, true).unwrap_or(0));
        let chars = read_u32_endian(entry, CHARS_OFF, true).unwrap_or(0);
        let is_unbacked =
            file_size == 0 || file_off == 0 || ((chars & PE_SEC_CNT_UNINIT) != 0 && file_off == 0);
        let va_raw = img_base.checked_add(rva).unwrap_or(rva);
        let entropy = if opts.compute_section_entropy {
            section_entropy_budgeted(bytes, file_off, file_size, is_unbacked, budget)
        } else {
            None
        };
        info.sections.push(SectionEntry {
            name,
            file_offset: format!("0x{:x}", file_off),
            file_offset_raw: file_off,
            file_size,
            va: format!("0x{:x}", va_raw),
            va_raw,
            rva_raw: rva,
            vsize,
            perms: pe_sec_perms(chars),
            entropy,
            is_unbacked,
            is_alloc: true,
        });
    }
    if num_sec > MAX_SECTIONS {
        info.sections_truncated = true;
    }
}

fn populate_pe_sections(
    bytes: &[u8],
    sections: &[pe_sec::SectionTable],
    image_base: u64,
    opts: ParseOptions,
    budget: &mut usize,
    info: &mut ContainerInfo,
) {
    for sec in sections {
        if info.sections.len() >= MAX_SECTIONS {
            info.sections_truncated = true;
            break;
        }
        let name = sec
            .name()
            .map(sanitize_name)
            .unwrap_or_else(|_| "<invalid>".to_string());
        let file_off = u64::from(sec.pointer_to_raw_data);
        let file_size = u64::from(sec.size_of_raw_data);
        let rva = u64::from(sec.virtual_address);
        let va_raw = image_base.checked_add(rva).unwrap_or(rva);
        let vsize = u64::from(sec.virtual_size);
        let is_unbacked = file_size == 0
            || file_off == 0
            || ((sec.characteristics & PE_SEC_CNT_UNINIT) != 0 && file_off == 0);
        let entropy = if opts.compute_section_entropy {
            section_entropy_budgeted(bytes, file_off, file_size, is_unbacked, budget)
        } else {
            None
        };
        info.sections.push(SectionEntry {
            name,
            file_offset: format!("0x{:x}", file_off),
            file_offset_raw: file_off,
            file_size,
            va: format!("0x{:x}", va_raw),
            va_raw,
            rva_raw: rva,
            vsize,
            perms: pe_sec_perms(sec.characteristics),
            entropy,
            is_unbacked,
            is_alloc: true,
        });
    }
}

fn populate_pe_symbols(pe: &PE<'_>, info: &mut ContainerInfo) {
    for imp in &pe.imports {
        if info.imports.len() >= MAX_SYMBOLS {
            info.imports_truncated = true;
            break;
        }
        let dll = sanitize_name(imp.dll);
        let sym = sanitize_name(&imp.name);
        info.imports.push(sanitize_name(&format!("{}!{}", dll, sym)));
    }
    for exp in &pe.exports {
        if info.exports.len() >= MAX_SYMBOLS {
            info.exports_truncated = true;
            break;
        }
        let label = exp
            .name
            .map(sanitize_name)
            .unwrap_or_else(|| format!("rva:0x{:x}", exp.rva));
        info.exports.push(label);
    }
}

pub(crate) fn pe_machine_name(machine: u16) -> &'static str {
    match machine {
        pe_hdr::COFF_MACHINE_X86 => "x86",
        pe_hdr::COFF_MACHINE_X86_64 => "x86_64",
        pe_hdr::COFF_MACHINE_ARM => "arm",
        pe_hdr::COFF_MACHINE_ARM64 => "aarch64",
        pe_hdr::COFF_MACHINE_RISCV64 => "riscv64",
        _ => "unknown",
    }
}

pub(crate) fn pe_sec_perms(chars: u32) -> String {
    let mut s = String::with_capacity(PERMS_LEN);
    s.push(if (chars & PE_SEC_MEM_READ) != 0 { 'R' } else { '-' });
    s.push(if (chars & PE_SEC_MEM_WRITE) != 0 { 'W' } else { '-' });
    s.push(if (chars & PE_SEC_MEM_EXEC) != 0 { 'X' } else { '-' });
    s
}
