//! Bounded, zero-copy manual container header sniffing for ELF32/64 (LE/BE), PE32/32+,
//! Mach-O thin 32/64 (LE/BE), and Universal Fat Mach-O 32/64.

use hexing_plugin_sdk::text::sanitize_single_line_text;
use serde::Serialize;

use crate::arch::{ArchKind, guess_arch_from_prologues};

pub(crate) const MAX_PHDRS: usize = 256;
pub(crate) const MAX_SECTIONS: usize = 4096;
pub(crate) const MAX_PE_SECTIONS: usize = 512;
pub(crate) const MAX_CODE_REGIONS: usize = 32;
pub(crate) const MAX_VA_MAPPINGS: usize = 256;

pub(crate) const BITS_32: u8 = 32;
pub(crate) const BITS_64: u8 = 64;
pub(crate) const U16_BYTES: usize = 2;
pub(crate) const U32_BYTES: usize = 4;
pub(crate) const U64_BYTES: usize = 8;

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELF_CLASS_OFF: usize = 4;
const ELF_DATA_OFF: usize = 5;
const ELF_CLASS_32: u8 = 1;
const ELF_CLASS_64: u8 = 2;
const ELF_DATA_LE: u8 = 1;
const ELF_DATA_BE: u8 = 2;
pub(crate) const ELF_HDR32_SIZE: usize = 52;
pub(crate) const ELF_HDR64_SIZE: usize = 64;
const ELF_MACHINE_OFF: usize = 18;
const ELF_ENTRY_OFF: usize = 24;
const ELF32_PHOFF_OFF: usize = 28;
const ELF32_SHOFF_OFF: usize = 32;
const ELF32_PHENTSIZE_OFF: usize = 42;
const ELF32_PHNUM_OFF: usize = 44;
const ELF32_SHENTSIZE_OFF: usize = 46;
const ELF32_SHNUM_OFF: usize = 48;
const ELF64_PHOFF_OFF: usize = 32;
const ELF64_SHOFF_OFF: usize = 40;
const ELF64_PHENTSIZE_OFF: usize = 54;
const ELF64_PHNUM_OFF: usize = 56;
const ELF64_SHENTSIZE_OFF: usize = 58;
const ELF64_SHNUM_OFF: usize = 60;
pub(crate) const ELF_PHDR32_MIN: usize = 32;
pub(crate) const ELF_PHDR64_MIN: usize = 56;
pub(crate) const ELF_SHDR32_MIN: usize = 40;
pub(crate) const ELF_SHDR64_MIN: usize = 64;
const ELF32_PH_OFFSET_OFF: usize = 4;
const ELF32_PH_VADDR_OFF: usize = 8;
const ELF32_PH_FILESZ_OFF: usize = 16;
const ELF32_PH_FLAGS_OFF: usize = 24;
const ELF64_PH_FLAGS_OFF: usize = 4;
const ELF64_PH_OFFSET_OFF: usize = 8;
const ELF64_PH_VADDR_OFF: usize = 16;
const ELF64_PH_FILESZ_OFF: usize = 32;
const ELF_SH_TYPE_OFF: usize = 4;
const ELF_SHT_NOBITS: u32 = 8;
const ELF32_SH_FLAGS_OFF: usize = 8;
const ELF32_SH_ADDR_OFF: usize = 12;
const ELF32_SH_OFFSET_OFF: usize = 16;
pub(crate) const ELF32_SH_SIZE_OFF: usize = 20;
pub(crate) const ELF32_SH_INFO_OFF: usize = 28;
const ELF64_SH_FLAGS_OFF: usize = 8;
const ELF64_SH_ADDR_OFF: usize = 16;
const ELF64_SH_OFFSET_OFF: usize = 24;
pub(crate) const ELF64_SH_SIZE_OFF: usize = 32;
pub(crate) const ELF64_SH_INFO_OFF: usize = 44;
const ELF_PT_LOAD: u32 = 1;
const ELF_PF_X: u32 = 1;
const ELF_SHF_EXECINSTR: u64 = 0x4;
pub(crate) const ELF_PN_XNUM: u16 = 0xFFFF;
const ELF_EM_386: u16 = 3;
const ELF_EM_MIPS: u16 = 8;
const ELF_EM_ARM: u16 = 40;
const ELF_EM_X86_64: u16 = 62;
const ELF_EM_AARCH64: u16 = 183;
const ELF_EM_RISCV: u16 = 243;

pub(crate) const PE_DOS_MIN_SIZE: usize = 64;
pub(crate) const PE_LFANEW_OFF: usize = 60;
pub(crate) const PE_SIG_LEN: usize = 4;
pub(crate) const PE_COFF_SIZE: usize = 20;
pub(crate) const PE_COFF_NUM_SEC_OFF: usize = 2;
pub(crate) const PE_COFF_OPT_SIZE_OFF: usize = 16;
const PE_OPT_ENTRY_RVA_OFF: usize = 16;
const PE_OPT64_IMAGEBASE_OFF: usize = 24;
const PE_OPT32_IMAGEBASE_OFF: usize = 28;
const PE_OPT_HDR_SIZE_OFF: usize = 60;
const PE_OPT32_MIN_BASE_LEN: usize = PE_OPT32_IMAGEBASE_OFF + U32_BYTES;
const PE_OPT64_MIN_BASE_LEN: usize = PE_OPT64_IMAGEBASE_OFF + U64_BYTES;
const PE_OPT_HDR_SIZE_END: usize = PE_OPT_HDR_SIZE_OFF + U32_BYTES;
pub(crate) const PE_SECTION_SIZE: usize = 40;
const PE_SEC_NAME_LEN: usize = 8;
const PE_SEC_VSIZE_OFF: usize = 8;
const PE_SEC_VADDR_OFF: usize = 12;
const PE_SEC_RAWSZ_OFF: usize = 16;
const PE_SEC_RAWPTR_OFF: usize = 20;
const PE_SEC_CHARS_OFF: usize = 36;
const PE_OPT_MAGIC_32: u16 = 0x010B;
const PE_OPT_MAGIC_64: u16 = 0x020B;
const PE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const PE_SCN_CNT_CODE: u32 = 0x0000_0020;
const PE_MACHINE_I386: u16 = 0x014C;
const PE_MACHINE_AMD64: u16 = 0x8664;
const PE_MACHINE_ARM: u16 = 0x01C0;
const PE_MACHINE_ARMNT: u16 = 0x01C4;
const PE_MACHINE_ARM64: u16 = 0xAA64;
const PE_MACHINE_RISCV32: u16 = 0x5032;
const PE_MACHINE_RISCV64: u16 = 0x5064;

/// Executable code region recovered from a container header.
#[derive(Debug, Clone, Serialize)]
pub struct CodeRegion {
    pub name: String,
    pub file_offset: u64,
    pub va: u64,
    pub size: u64,
}

/// Complete container & architecture detection result.
#[derive(Debug, Clone)]
pub struct DetectedContainer {
    pub format: String,
    pub arch: ArchKind,
    pub arch_source: &'static str,
    pub bits: u8,
    pub endian: &'static str,
    pub entry_va: Option<u64>,
    pub entry_file_offset: Option<u64>,
    pub thumb_entry: bool,
    pub code_regions: Vec<CodeRegion>,
    pub va_mappings: Vec<CodeRegion>,
    pub warning: Option<String>,
}

impl DetectedContainer {
    pub fn is_recognized_container(&self) -> bool {
        self.arch_source == "container_header"
    }

    pub fn map_file_offset_to_va(&self, file_offset: u64) -> Option<u64> {
        for r in self.code_regions.iter().chain(self.va_mappings.iter()) {
            let end = r.file_offset.saturating_add(r.size);
            if file_offset >= r.file_offset && file_offset < end {
                return r.va.checked_add(file_offset - r.file_offset);
            }
        }
        None
    }
}

/// Detects container format, architecture, entry point, and executable code regions.
pub fn detect_container(bytes: &[u8], slice_offset: u64) -> DetectedContainer {
    if slice_offset == 0 {
        if let Some(det) = try_parse_elf(bytes) {
            return det;
        }
        if let Some(det) = try_parse_pe(bytes) {
            return det;
        }
        if let Some(det) = crate::container_macho::try_parse_macho_or_fat(bytes) {
            return det;
        }
    }
    detect_raw_fallback(bytes, slice_offset)
}

pub(crate) fn detect_raw_fallback(bytes: &[u8], slice_offset: u64) -> DetectedContainer {
    if let Some(arch) = guess_arch_from_prologues(bytes) {
        return DetectedContainer {
            format: "raw".to_string(),
            arch,
            arch_source: "prologue_heuristic",
            bits: arch.bits(),
            endian: arch.endian_str(),
            entry_va: None,
            entry_file_offset: None,
            thumb_entry: false,
            code_regions: Vec::new(),
            va_mappings: Vec::new(),
            warning: None,
        };
    }
    let warn = if slice_offset > 0 {
        Some("arch defaulted to x86_64 on non-zero slice; pass explicit arch if target differs".to_string())
    } else {
        None
    };
    DetectedContainer {
        format: "raw".to_string(),
        arch: ArchKind::X86_64,
        arch_source: "default_x86_64",
        bits: BITS_64,
        endian: "little",
        entry_va: None,
        entry_file_offset: None,
        thumb_entry: false,
        code_regions: Vec::new(),
        va_mappings: Vec::new(),
        warning: warn,
    }
}

// ---------- Byte reading helpers (bounds-checked, zero-copy) ----------

pub(crate) fn read_u16(bytes: &[u8], off: usize, le: bool) -> Option<u16> {
    let arr: [u8; U16_BYTES] = bytes.get(off..off.checked_add(U16_BYTES)?)?.try_into().ok()?;
    Some(if le { u16::from_le_bytes(arr) } else { u16::from_be_bytes(arr) })
}

pub(crate) fn read_u32(bytes: &[u8], off: usize, le: bool) -> Option<u32> {
    let arr: [u8; U32_BYTES] = bytes.get(off..off.checked_add(U32_BYTES)?)?.try_into().ok()?;
    Some(if le { u32::from_le_bytes(arr) } else { u32::from_be_bytes(arr) })
}

pub(crate) fn read_u64(bytes: &[u8], off: usize, le: bool) -> Option<u64> {
    let arr: [u8; U64_BYTES] = bytes.get(off..off.checked_add(U64_BYTES)?)?.try_into().ok()?;
    Some(if le { u64::from_le_bytes(arr) } else { u64::from_be_bytes(arr) })
}

pub(crate) fn read_cstr_bounded(bytes: &[u8], off: usize, max_len: usize) -> String {
    let Some(tail) = bytes.get(off..) else {
        return String::new();
    };
    let limit = tail.len().min(max_len);
    let end = tail[..limit].iter().position(|&b| b == 0).unwrap_or(limit);
    sanitize_single_line_text(&String::from_utf8_lossy(&tail[..end]))
}

pub(crate) fn push_warning(dst: &mut Option<String>, msg: &str) {
    match dst {
        Some(existing) if !existing.contains(msg) => {
            existing.push_str("; ");
            existing.push_str(msg);
        }
        Some(_) => {}
        None => *dst = Some(msg.to_string()),
    }
}

// ---------- ELF32/64 LE/BE ----------

pub(crate) struct ElfHeader {
    pub(crate) is_64: bool,
    pub(crate) le: bool,
    pub(crate) e_machine: u16,
    pub(crate) e_entry: u64,
    pub(crate) e_phoff: u64,
    pub(crate) e_shoff: u64,
    pub(crate) e_phentsize: usize,
    pub(crate) e_phnum: u16,
    pub(crate) e_shentsize: usize,
    pub(crate) e_shnum: u16,
}

pub(crate) fn parse_elf_header(bytes: &[u8]) -> Option<ElfHeader> {
    if bytes.len() < ELF_HDR32_SIZE || !bytes.starts_with(ELF_MAGIC) {
        return None;
    }
    let is_64 = match bytes[ELF_CLASS_OFF] {
        ELF_CLASS_32 => false,
        ELF_CLASS_64 => true,
        _ => return None,
    };
    let le = match bytes[ELF_DATA_OFF] {
        ELF_DATA_LE => true,
        ELF_DATA_BE => false,
        _ => return None,
    };
    if is_64 && bytes.len() < ELF_HDR64_SIZE {
        return None;
    }
    let e_machine = read_u16(bytes, ELF_MACHINE_OFF, le)?;
    if is_64 {
        Some(ElfHeader {
            is_64: true,
            le,
            e_machine,
            e_entry: read_u64(bytes, ELF_ENTRY_OFF, le)?,
            e_phoff: read_u64(bytes, ELF64_PHOFF_OFF, le)?,
            e_shoff: read_u64(bytes, ELF64_SHOFF_OFF, le)?,
            e_phentsize: read_u16(bytes, ELF64_PHENTSIZE_OFF, le)? as usize,
            e_phnum: read_u16(bytes, ELF64_PHNUM_OFF, le)?,
            e_shentsize: read_u16(bytes, ELF64_SHENTSIZE_OFF, le)? as usize,
            e_shnum: read_u16(bytes, ELF64_SHNUM_OFF, le)?,
        })
    } else {
        Some(ElfHeader {
            is_64: false,
            le,
            e_machine,
            e_entry: u64::from(read_u32(bytes, ELF_ENTRY_OFF, le)?),
            e_phoff: u64::from(read_u32(bytes, ELF32_PHOFF_OFF, le)?),
            e_shoff: u64::from(read_u32(bytes, ELF32_SHOFF_OFF, le)?),
            e_phentsize: read_u16(bytes, ELF32_PHENTSIZE_OFF, le)? as usize,
            e_phnum: read_u16(bytes, ELF32_PHNUM_OFF, le)?,
            e_shentsize: read_u16(bytes, ELF32_SHENTSIZE_OFF, le)? as usize,
            e_shnum: read_u16(bytes, ELF32_SHNUM_OFF, le)?,
        })
    }
}

pub(crate) fn map_elf_arch(hdr: &ElfHeader, warning: &mut Option<String>) -> (ArchKind, u64, bool) {
    let mut thumb_entry = false;
    let mut entry_va = hdr.e_entry;
    let arch = match hdr.e_machine {
        ELF_EM_X86_64 => ArchKind::X86_64,
        ELF_EM_386 => ArchKind::X86,
        ELF_EM_AARCH64 => {
            if !hdr.le {
                push_warning(warning, "big-endian AArch64 ELF detected; disassembling as little-endian");
            }
            ArchKind::Arm64
        }
        ELF_EM_ARM => {
            if !hdr.le {
                push_warning(warning, "big-endian ARM ELF detected; disassembling as little-endian");
            }
            if (hdr.e_entry & 1) == 1 {
                thumb_entry = true;
                entry_va = hdr.e_entry & !1;
                ArchKind::Thumb
            } else {
                ArchKind::Arm
            }
        }
        ELF_EM_RISCV => {
            if hdr.is_64 { ArchKind::RiscV64 } else { ArchKind::RiscV32 }
        }
        ELF_EM_MIPS => match (hdr.is_64, hdr.le) {
            (true, true) => ArchKind::Mips64,
            (true, false) => ArchKind::Mips64Be,
            (false, true) => ArchKind::Mips32,
            (false, false) => ArchKind::Mips32Be,
        },
        other => {
            push_warning(warning, &format!("unmapped ELF e_machine {}; defaulted to x86_64", other));
            ArchKind::X86_64
        }
    };
    (arch, entry_va, thumb_entry)
}

fn elf_effective_counts(bytes: &[u8], hdr: &ElfHeader) -> (usize, usize) {
    let mut phnum = usize::from(hdr.e_phnum);
    let mut shnum = usize::from(hdr.e_shnum);
    let min_sh = if hdr.is_64 { ELF_SHDR64_MIN } else { ELF_SHDR32_MIN };
    if hdr.e_shoff > 0 && hdr.e_shentsize >= min_sh && let Ok(sh0) = usize::try_from(hdr.e_shoff) {
        if hdr.e_shnum == 0 {
            let ext = if hdr.is_64 {
                read_u64(bytes, sh0.saturating_add(ELF64_SH_SIZE_OFF), hdr.le)
            } else {
                read_u32(bytes, sh0.saturating_add(ELF32_SH_SIZE_OFF), hdr.le).map(u64::from)
            };
            if let Some(n) = ext {
                shnum = usize::try_from(n).unwrap_or(MAX_SECTIONS);
            }
        }
        if hdr.e_phnum == ELF_PN_XNUM {
            let info_off = if hdr.is_64 { ELF64_SH_INFO_OFF } else { ELF32_SH_INFO_OFF };
            if let Some(n) = read_u32(bytes, sh0.saturating_add(info_off), hdr.le) {
                phnum = n as usize;
            }
        }
    }
    (phnum, shnum)
}

pub(crate) struct ElfPhdrScan {
    pub(crate) code_regions: Vec<CodeRegion>,
    pub(crate) va_mappings: Vec<CodeRegion>,
    pub(crate) entry_off: Option<u64>,
}

pub(crate) fn collect_elf_phdrs_from_table(
    table: &[u8],
    base: usize,
    hdr: &ElfHeader,
    phnum: usize,
    entry_va: u64,
    has_entry: bool,
    warning: &mut Option<String>,
) -> ElfPhdrScan {
    let count = phnum.min(MAX_PHDRS);
    if phnum > MAX_PHDRS {
        push_warning(warning, "ELF program headers capped at 256");
    }
    let mut regions = Vec::new();
    let mut va_mappings = Vec::new();
    let mut entry_off = None;
    for idx in 0..count {
        let Some(off) = idx.checked_mul(hdr.e_phentsize).and_then(|d| base.checked_add(d)) else {
            break;
        };
        let Some((p_type, p_flags, p_offset, p_vaddr, p_filesz)) = read_elf_phdr(table, off, hdr)
        else {
            break;
        };
        if p_type != ELF_PT_LOAD || p_filesz == 0 {
            continue;
        }
        let end_va = p_vaddr.saturating_add(p_filesz);
        if has_entry && entry_off.is_none() && entry_va >= p_vaddr && entry_va < end_va {
            entry_off = p_offset.checked_add(entry_va - p_vaddr);
        }
        let seg = CodeRegion {
            name: format!("PT_LOAD#{}", idx),
            file_offset: p_offset,
            va: p_vaddr,
            size: p_filesz,
        };
        if (p_flags & ELF_PF_X) != 0 && regions.len() < MAX_CODE_REGIONS {
            regions.push(seg);
        } else if va_mappings.len() < MAX_VA_MAPPINGS {
            va_mappings.push(seg);
        }
    }
    ElfPhdrScan {
        code_regions: regions,
        va_mappings,
        entry_off,
    }
}

fn collect_elf_phdrs(
    bytes: &[u8],
    hdr: &ElfHeader,
    phnum: usize,
    entry_va: u64,
    has_entry: bool,
    warning: &mut Option<String>,
) -> ElfPhdrScan {
    let min_ent = if hdr.is_64 { ELF_PHDR64_MIN } else { ELF_PHDR32_MIN };
    if phnum == 0 || hdr.e_phoff == 0 || hdr.e_phentsize < min_ent {
        return ElfPhdrScan {
            code_regions: Vec::new(),
            va_mappings: Vec::new(),
            entry_off: None,
        };
    }
    let Ok(base) = usize::try_from(hdr.e_phoff) else {
        push_warning(warning, "ELF e_phoff overflows address space");
        return ElfPhdrScan {
            code_regions: Vec::new(),
            va_mappings: Vec::new(),
            entry_off: None,
        };
    };
    collect_elf_phdrs_from_table(bytes, base, hdr, phnum, entry_va, has_entry, warning)
}

fn read_elf_phdr(bytes: &[u8], off: usize, hdr: &ElfHeader) -> Option<(u32, u32, u64, u64, u64)> {
    let le = hdr.le;
    if hdr.is_64 {
        Some((
            read_u32(bytes, off, le)?,
            read_u32(bytes, off.checked_add(ELF64_PH_FLAGS_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_PH_OFFSET_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_PH_VADDR_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_PH_FILESZ_OFF)?, le)?,
        ))
    } else {
        Some((
            read_u32(bytes, off, le)?,
            read_u32(bytes, off.checked_add(ELF32_PH_FLAGS_OFF)?, le)?,
            u64::from(read_u32(bytes, off.checked_add(ELF32_PH_OFFSET_OFF)?, le)?),
            u64::from(read_u32(bytes, off.checked_add(ELF32_PH_VADDR_OFF)?, le)?),
            u64::from(read_u32(bytes, off.checked_add(ELF32_PH_FILESZ_OFF)?, le)?),
        ))
    }
}

pub(crate) fn collect_elf_exec_sections_from_table(
    table: &[u8],
    base: usize,
    hdr: &ElfHeader,
    shnum: usize,
    warning: &mut Option<String>,
) -> Vec<CodeRegion> {
    if shnum > MAX_SECTIONS {
        push_warning(warning, "ELF section headers capped at 4096");
    }
    let count = shnum.min(MAX_SECTIONS);
    let mut regions = Vec::new();
    for idx in 0..count {
        let Some(off) = idx.checked_mul(hdr.e_shentsize).and_then(|d| base.checked_add(d)) else {
            break;
        };
        let Some((sh_type, sh_flags, sh_addr, sh_offset, sh_size)) = read_elf_shdr(table, off, hdr)
        else {
            break;
        };
        if sh_type == ELF_SHT_NOBITS {
            continue;
        }
        if (sh_flags & ELF_SHF_EXECINSTR) != 0 && sh_size > 0 && regions.len() < MAX_CODE_REGIONS {
            regions.push(CodeRegion {
                name: format!("SHDR#{}", idx),
                file_offset: sh_offset,
                va: sh_addr,
                size: sh_size,
            });
        }
    }
    regions
}

fn collect_elf_exec_sections(
    bytes: &[u8],
    hdr: &ElfHeader,
    shnum: usize,
    warning: &mut Option<String>,
) -> Vec<CodeRegion> {
    let min_ent = if hdr.is_64 { ELF_SHDR64_MIN } else { ELF_SHDR32_MIN };
    if shnum == 0 || hdr.e_shoff == 0 || hdr.e_shentsize < min_ent {
        return Vec::new();
    }
    let Ok(base) = usize::try_from(hdr.e_shoff) else {
        push_warning(warning, "ELF e_shoff overflows address space");
        return Vec::new();
    };
    collect_elf_exec_sections_from_table(bytes, base, hdr, shnum, warning)
}

fn read_elf_shdr(bytes: &[u8], off: usize, hdr: &ElfHeader) -> Option<(u32, u64, u64, u64, u64)> {
    let le = hdr.le;
    let sh_type = read_u32(bytes, off.checked_add(ELF_SH_TYPE_OFF)?, le)?;
    if hdr.is_64 {
        Some((
            sh_type,
            read_u64(bytes, off.checked_add(ELF64_SH_FLAGS_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_SH_ADDR_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_SH_OFFSET_OFF)?, le)?,
            read_u64(bytes, off.checked_add(ELF64_SH_SIZE_OFF)?, le)?,
        ))
    } else {
        Some((
            sh_type,
            u64::from(read_u32(bytes, off.checked_add(ELF32_SH_FLAGS_OFF)?, le)?),
            u64::from(read_u32(bytes, off.checked_add(ELF32_SH_ADDR_OFF)?, le)?),
            u64::from(read_u32(bytes, off.checked_add(ELF32_SH_OFFSET_OFF)?, le)?),
            u64::from(read_u32(bytes, off.checked_add(ELF32_SH_SIZE_OFF)?, le)?),
        ))
    }
}

fn try_parse_elf(bytes: &[u8]) -> Option<DetectedContainer> {
    let hdr = parse_elf_header(bytes)?;
    let mut warning = None;
    let (arch, entry_va, thumb_entry) = map_elf_arch(&hdr, &mut warning);
    let (phnum, shnum) = elf_effective_counts(bytes, &hdr);
    let has_entry = hdr.e_entry != 0;
    let ph_scan = collect_elf_phdrs(bytes, &hdr, phnum, entry_va, has_entry, &mut warning);
    let mut regions = ph_scan.code_regions;
    if regions.is_empty() {
        regions = collect_elf_exec_sections(bytes, &hdr, shnum, &mut warning);
    }
    let fmt = if hdr.is_64 { "ELF64" } else { "ELF32" }.to_string();
    Some(DetectedContainer {
        format: fmt,
        arch,
        arch_source: "container_header",
        bits: if hdr.is_64 { BITS_64 } else { BITS_32 },
        endian: if hdr.le { "little" } else { "big" },
        entry_va: has_entry.then_some(entry_va),
        entry_file_offset: ph_scan.entry_off,
        thumb_entry,
        code_regions: regions,
        va_mappings: ph_scan.va_mappings,
        warning,
    })
}

// ---------- PE32 / PE32+ ----------

pub(crate) fn map_pe_arch(machine: u16, warning: &mut Option<String>) -> ArchKind {
    match machine {
        PE_MACHINE_AMD64 => ArchKind::X86_64,
        PE_MACHINE_I386 => ArchKind::X86,
        PE_MACHINE_ARM64 => ArchKind::Arm64,
        PE_MACHINE_ARMNT => ArchKind::Thumb,
        PE_MACHINE_ARM => ArchKind::Arm,
        PE_MACHINE_RISCV64 => ArchKind::RiscV64,
        PE_MACHINE_RISCV32 => ArchKind::RiscV32,
        other => {
            push_warning(warning, &format!("unmapped PE machine 0x{:04x}; defaulted to x86_64", other));
            ArchKind::X86_64
        }
    }
}

pub(crate) struct PeOptFields {
    pub(crate) is_64: bool,
    pub(crate) entry_rva: u64,
    pub(crate) image_base: u64,
    pub(crate) size_of_headers: u64,
}

pub(crate) fn parse_pe_optional_header(
    bytes: &[u8],
    opt_off: usize,
    opt_size: usize,
) -> Option<PeOptFields> {
    if opt_size < U16_BYTES {
        return None;
    }
    let opt_magic = read_u16(bytes, opt_off, true)?;
    let is_64 = match opt_magic {
        PE_OPT_MAGIC_32 => false,
        PE_OPT_MAGIC_64 => true,
        _ => return None,
    };
    let min_base_len = if is_64 { PE_OPT64_MIN_BASE_LEN } else { PE_OPT32_MIN_BASE_LEN };
    if opt_size < min_base_len {
        return None;
    }
    let entry_rva = u64::from(read_u32(bytes, opt_off.checked_add(PE_OPT_ENTRY_RVA_OFF)?, true)?);
    let image_base = if is_64 {
        read_u64(bytes, opt_off.checked_add(PE_OPT64_IMAGEBASE_OFF)?, true)?
    } else {
        u64::from(read_u32(bytes, opt_off.checked_add(PE_OPT32_IMAGEBASE_OFF)?, true)?)
    };
    let size_of_headers = if opt_size >= PE_OPT_HDR_SIZE_END {
        u64::from(read_u32(bytes, opt_off.checked_add(PE_OPT_HDR_SIZE_OFF)?, true).unwrap_or(0))
    } else {
        0
    };
    Some(PeOptFields {
        is_64,
        entry_rva,
        image_base,
        size_of_headers,
    })
}

fn try_parse_pe(bytes: &[u8]) -> Option<DetectedContainer> {
    if bytes.len() < PE_DOS_MIN_SIZE || !bytes.starts_with(b"MZ") {
        return None;
    }
    let e_lfanew = read_u32(bytes, PE_LFANEW_OFF, true)? as usize;
    let sig_end = e_lfanew.checked_add(PE_SIG_LEN)?;
    if bytes.get(e_lfanew..sig_end)? != b"PE\0\0" {
        return None;
    }
    let coff_off = sig_end;
    let machine = read_u16(bytes, coff_off, true)?;
    let num_sections = read_u16(bytes, coff_off.checked_add(PE_COFF_NUM_SEC_OFF)?, true)? as usize;
    let opt_size = read_u16(bytes, coff_off.checked_add(PE_COFF_OPT_SIZE_OFF)?, true)? as usize;
    let opt_off = coff_off.checked_add(PE_COFF_SIZE)?;
    let opt = parse_pe_optional_header(bytes, opt_off, opt_size)?;
    let sec_table_off = opt_off.checked_add(opt_size)?;
    Some(finalize_pe_container(
        bytes,
        sec_table_off,
        machine,
        num_sections,
        &opt,
        bytes.len() as u64,
    ))
}

pub(crate) fn finalize_pe_container(
    bytes: &[u8],
    sec_table_off: usize,
    machine: u16,
    num_sections: usize,
    opt: &PeOptFields,
    total_file_len: u64,
) -> DetectedContainer {
    let mut warning = None;
    if num_sections > MAX_PE_SECTIONS {
        push_warning(&mut warning, "PE section headers capped at 512");
    }
    let arch = map_pe_arch(machine, &mut warning);
    let effective_rva = if arch.is_thumb() { opt.entry_rva & !1 } else { opt.entry_rva };
    let (regions, va_mappings, mut entry_off) =
        collect_pe_sections(bytes, sec_table_off, num_sections, opt.image_base, effective_rva);
    let hdr_limit = opt.size_of_headers.min(total_file_len);
    if entry_off.is_none() && effective_rva != 0 && effective_rva < hdr_limit {
        entry_off = Some(effective_rva);
    }
    let entry_va = (effective_rva != 0)
        .then(|| opt.image_base.checked_add(effective_rva))
        .flatten();
    DetectedContainer {
        format: if opt.is_64 { "PE32+" } else { "PE32" }.to_string(),
        arch,
        arch_source: "container_header",
        bits: if opt.is_64 { BITS_64 } else { BITS_32 },
        endian: "little",
        entry_va,
        entry_file_offset: entry_off,
        thumb_entry: arch == ArchKind::Thumb,
        code_regions: regions,
        va_mappings,
        warning,
    }
}

pub(crate) fn collect_pe_sections(
    bytes: &[u8],
    sec_table_off: usize,
    num_sections: usize,
    image_base: u64,
    entry_rva: u64,
) -> (Vec<CodeRegion>, Vec<CodeRegion>, Option<u64>) {
    let mut regions = Vec::new();
    let mut va_mappings = Vec::new();
    let mut entry_off = None;
    let count = num_sections.min(MAX_PE_SECTIONS);
    for idx in 0..count {
        let Some(off) = idx.checked_mul(PE_SECTION_SIZE).and_then(|d| sec_table_off.checked_add(d))
        else {
            break;
        };
        if off.checked_add(PE_SECTION_SIZE).is_none_or(|e| e > bytes.len()) {
            break;
        }
        let name = read_cstr_bounded(bytes, off, PE_SEC_NAME_LEN);
        let virt_size = u64::from(read_u32(bytes, off + PE_SEC_VSIZE_OFF, true).unwrap_or(0));
        let virt_addr = u64::from(read_u32(bytes, off + PE_SEC_VADDR_OFF, true).unwrap_or(0));
        let raw_size = u64::from(read_u32(bytes, off + PE_SEC_RAWSZ_OFF, true).unwrap_or(0));
        let raw_ptr = u64::from(read_u32(bytes, off + PE_SEC_RAWPTR_OFF, true).unwrap_or(0));
        let chars = read_u32(bytes, off + PE_SEC_CHARS_OFF, true).unwrap_or(0);
        if raw_ptr == 0 || raw_size == 0 {
            continue;
        }
        let eff_vsize = if virt_size == 0 { raw_size } else { virt_size };
        let file_span = eff_vsize.min(raw_size);
        if entry_rva != 0 && entry_off.is_none() && entry_rva >= virt_addr {
            let delta = entry_rva - virt_addr;
            if delta < file_span {
                entry_off = raw_ptr.checked_add(delta);
            }
        }
        if let Some(va) = image_base.checked_add(virt_addr) {
            let reg = CodeRegion {
                name: if name.is_empty() { format!("SEC#{}", idx) } else { name },
                file_offset: raw_ptr,
                va,
                size: file_span,
            };
            if (chars & (PE_SCN_MEM_EXECUTE | PE_SCN_CNT_CODE)) != 0
                && regions.len() < MAX_CODE_REGIONS
            {
                regions.push(reg);
            } else if va_mappings.len() < MAX_VA_MAPPINGS {
                va_mappings.push(reg);
            }
        }
    }
    (regions, va_mappings, entry_off)
}
