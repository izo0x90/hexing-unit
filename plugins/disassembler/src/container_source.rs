//! Scatter-read container detection backed by C-ABI v3 `ByteSource`.
//!
//! Resolves ELF32/64, PE32/32+, Mach-O thin, and Universal Fat Mach-O headers,
//! executable regions, and full VA mappings from `source[0x0..]` even when the
//! cursor/viewport sits megabytes deep inside a multi-GiB binary.

use hexing_plugin_sdk::ByteSource;

use crate::container::{
    BITS_32, BITS_64, CodeRegion, DetectedContainer, ELF_HDR32_SIZE, ELF_PHDR32_MIN,
    ELF_PHDR64_MIN, ELF_PN_XNUM, ELF_SHDR32_MIN, ELF_SHDR64_MIN, ELF32_SH_INFO_OFF,
    ELF32_SH_SIZE_OFF, ELF64_SH_INFO_OFF, ELF64_SH_SIZE_OFF, ElfHeader, ElfPhdrScan, MAX_PHDRS,
    MAX_PE_SECTIONS, MAX_SECTIONS, PE_COFF_NUM_SEC_OFF, PE_COFF_OPT_SIZE_OFF, PE_COFF_SIZE,
    PE_DOS_MIN_SIZE, PE_LFANEW_OFF, PE_SECTION_SIZE, PE_SIG_LEN, U32_BYTES,
    collect_elf_exec_sections_from_table, collect_elf_phdrs_from_table, detect_container,
    detect_raw_fallback, finalize_pe_container, map_elf_arch, parse_elf_header,
    parse_pe_optional_header, push_warning, read_u16, read_u32, read_u64,
};
use crate::container_macho::{
    FAT_MAGIC, FAT_MAGIC_64, FAT_NFAT_OFF, MACHO_HDR32_SIZE, MACHO_HDR64_SIZE,
    MACHO_SIZEOFCMDS_OFF, MAX_FAT_ARCHS, MH_CIGAM, MH_CIGAM_64, MH_MAGIC, MH_MAGIC_64,
    is_known_macho_cpu, is_thin_macho_magic, map_macho_cpu, parse_thin_macho, read_fat_arch_table,
};

const PROBE_HEADER_BYTES: usize = 4096;
const MAX_ELF_SH0_BYTES: usize = 256;
const MAX_ELF_TABLE_BYTES: usize = 256 * 1024;
const MAX_PE_HEADERS_BYTES: usize = 64 * 1024;
const MAX_MACHO_CMDS_BYTES: usize = 512 * 1024;

/// Detects container headers via `source[0x0..]` when available, falling back to
/// `slice_bytes` prologue heuristics for raw blobs and `derived://` buffers.
pub fn detect_container_from_source(
    source: ByteSource<'_>,
    slice_bytes: &[u8],
    slice_offset: u64,
) -> DetectedContainer {
    if !source.is_available() {
        return detect_container(slice_bytes, slice_offset);
    }
    if slice_offset == 0 && source.total_len() <= slice_bytes.len() as u64 {
        return detect_container(slice_bytes, 0);
    }
    let Ok(probe) = source.read_vec_at(0, PROBE_HEADER_BYTES, PROBE_HEADER_BYTES) else {
        return detect_container(slice_bytes, slice_offset);
    };
    if let Some(det) = try_parse_elf_from_source(&probe, source) {
        return det;
    }
    if let Some(det) = try_parse_pe_from_source(&probe, source) {
        return det;
    }
    if let Some(det) = try_parse_macho_from_source(&probe, source) {
        return det;
    }
    detect_raw_fallback(slice_bytes, slice_offset)
}

fn elf_effective_counts_from_source(hdr: &ElfHeader, source: ByteSource<'_>) -> (usize, usize) {
    let mut phnum = usize::from(hdr.e_phnum);
    let mut shnum = usize::from(hdr.e_shnum);
    let needs_sh0 = hdr.e_shnum == 0 || hdr.e_phnum == ELF_PN_XNUM;
    let min_sh = if hdr.is_64 { ELF_SHDR64_MIN } else { ELF_SHDR32_MIN };
    if !needs_sh0 || hdr.e_shoff == 0 || hdr.e_shentsize < min_sh {
        return (phnum, shnum);
    }
    let read_len = hdr.e_shentsize.min(MAX_ELF_SH0_BYTES);
    let Ok(sh0) = source.read_vec_at(hdr.e_shoff, read_len, MAX_ELF_SH0_BYTES) else {
        return (phnum, shnum);
    };
    if hdr.e_shnum == 0 {
        let ext = if hdr.is_64 {
            read_u64(&sh0, ELF64_SH_SIZE_OFF, hdr.le)
        } else {
            read_u32(&sh0, ELF32_SH_SIZE_OFF, hdr.le).map(u64::from)
        };
        if let Some(n) = ext {
            shnum = usize::try_from(n).unwrap_or(MAX_SECTIONS);
        }
    }
    if hdr.e_phnum == ELF_PN_XNUM {
        let info_off = if hdr.is_64 { ELF64_SH_INFO_OFF } else { ELF32_SH_INFO_OFF };
        if let Some(n) = read_u32(&sh0, info_off, hdr.le) {
            phnum = n as usize;
        }
    }
    (phnum, shnum)
}

fn collect_elf_phdrs_from_source(
    hdr: &ElfHeader,
    phnum: usize,
    entry_va: u64,
    has_entry: bool,
    source: ByteSource<'_>,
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
    let table_len = phnum
        .min(MAX_PHDRS)
        .saturating_mul(hdr.e_phentsize)
        .min(MAX_ELF_TABLE_BYTES);
    let Ok(table) = source.read_vec_at(hdr.e_phoff, table_len, MAX_ELF_TABLE_BYTES) else {
        push_warning(warning, "failed to read ELF program headers from byte source");
        return ElfPhdrScan {
            code_regions: Vec::new(),
            va_mappings: Vec::new(),
            entry_off: None,
        };
    };
    collect_elf_phdrs_from_table(&table, 0, hdr, phnum, entry_va, has_entry, warning)
}

fn collect_elf_exec_sections_from_source(
    hdr: &ElfHeader,
    shnum: usize,
    source: ByteSource<'_>,
    warning: &mut Option<String>,
) -> Vec<CodeRegion> {
    let min_ent = if hdr.is_64 { ELF_SHDR64_MIN } else { ELF_SHDR32_MIN };
    if shnum == 0 || hdr.e_shoff == 0 || hdr.e_shentsize < min_ent {
        return Vec::new();
    }
    let table_len = shnum
        .min(MAX_SECTIONS)
        .saturating_mul(hdr.e_shentsize)
        .min(MAX_ELF_TABLE_BYTES);
    let Ok(table) = source.read_vec_at(hdr.e_shoff, table_len, MAX_ELF_TABLE_BYTES) else {
        push_warning(warning, "failed to read ELF section headers from byte source");
        return Vec::new();
    };
    collect_elf_exec_sections_from_table(&table, 0, hdr, shnum, warning)
}

fn try_parse_elf_from_source(probe: &[u8], source: ByteSource<'_>) -> Option<DetectedContainer> {
    if probe.len() < ELF_HDR32_SIZE {
        return None;
    }
    let hdr = parse_elf_header(probe)?;
    let mut warning = None;
    let (arch, entry_va, thumb_entry) = map_elf_arch(&hdr, &mut warning);
    let (phnum, shnum) = elf_effective_counts_from_source(&hdr, source);
    let has_entry = hdr.e_entry != 0;
    let ph_scan =
        collect_elf_phdrs_from_source(&hdr, phnum, entry_va, has_entry, source, &mut warning);
    let mut regions = ph_scan.code_regions;
    if regions.is_empty() {
        regions = collect_elf_exec_sections_from_source(&hdr, shnum, source, &mut warning);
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

fn try_parse_pe_from_source(probe: &[u8], source: ByteSource<'_>) -> Option<DetectedContainer> {
    if probe.len() < PE_DOS_MIN_SIZE || !probe.starts_with(b"MZ") {
        return None;
    }
    let e_lfanew = u64::from(read_u32(probe, PE_LFANEW_OFF, true)?);
    let sig_coff_len = PE_SIG_LEN + PE_COFF_SIZE;
    let sig_coff = source.read_vec_at(e_lfanew, sig_coff_len, sig_coff_len).ok()?;
    if sig_coff.len() < sig_coff_len || &sig_coff[..PE_SIG_LEN] != b"PE\0\0" {
        return None;
    }
    let coff = &sig_coff[PE_SIG_LEN..];
    let machine = read_u16(coff, 0, true)?;
    let num_sections = read_u16(coff, PE_COFF_NUM_SEC_OFF, true)? as usize;
    let opt_size = read_u16(coff, PE_COFF_OPT_SIZE_OFF, true)? as usize;
    let opt_off = e_lfanew.checked_add(sig_coff_len as u64)?;
    let sec_bytes = num_sections.min(MAX_PE_SECTIONS).saturating_mul(PE_SECTION_SIZE);
    let total_need = opt_size.saturating_add(sec_bytes).min(MAX_PE_HEADERS_BYTES);
    let tail = source
        .read_vec_at(opt_off, total_need, MAX_PE_HEADERS_BYTES)
        .ok()?;
    let opt = parse_pe_optional_header(&tail, 0, opt_size)?;
    Some(finalize_pe_container(
        &tail,
        opt_size,
        machine,
        num_sections,
        &opt,
        source.total_len(),
    ))
}

fn read_thin_macho_from_source(
    source: ByteSource<'_>,
    slice_off: u64,
    max_slice_size: Option<u64>,
    format_override: Option<String>,
) -> Option<DetectedContainer> {
    let hdr = source
        .read_vec_at(slice_off, MACHO_HDR64_SIZE, MACHO_HDR64_SIZE)
        .ok()?;
    let magic_be = read_u32(&hdr, 0, false)?;
    let (is_64, le) = match magic_be {
        MH_MAGIC => (false, false),
        MH_CIGAM => (false, true),
        MH_MAGIC_64 => (true, false),
        MH_CIGAM_64 => (true, true),
        _ => return None,
    };
    let hdr_size = if is_64 { MACHO_HDR64_SIZE } else { MACHO_HDR32_SIZE };
    if hdr.len() < hdr_size {
        return None;
    }
    let sizeofcmds = read_u32(&hdr, MACHO_SIZEOFCMDS_OFF, le)? as usize;
    let slice_cap = max_slice_size
        .and_then(|sz| usize::try_from(sz).ok())
        .unwrap_or(MAX_MACHO_CMDS_BYTES)
        .min(MAX_MACHO_CMDS_BYTES);
    let want = hdr_size.saturating_add(sizeofcmds).min(slice_cap);
    let full = source
        .read_vec_at(slice_off, want, MAX_MACHO_CMDS_BYTES)
        .ok()?;
    parse_thin_macho(&full, slice_off, format_override)
}

fn try_parse_macho_from_source(probe: &[u8], source: ByteSource<'_>) -> Option<DetectedContainer> {
    let magic_be = read_u32(probe, 0, false)?;
    if magic_be == FAT_MAGIC || magic_be == FAT_MAGIC_64 {
        let nfat = read_u32(probe, FAT_NFAT_OFF, false)? as usize;
        if nfat == 0 || nfat > MAX_FAT_ARCHS {
            return None;
        }
        let slices = read_fat_arch_table(probe, nfat, magic_be == FAT_MAGIC_64)?;
        let fmt = format!("Mach-O Fat ({} slices)", nfat);
        for entry in &slices {
            let Ok(m_buf) = source.read_vec_at(entry.offset, U32_BYTES, U32_BYTES) else {
                continue;
            };
            let Some(m) = read_u32(&m_buf, 0, false) else {
                continue;
            };
            if !is_thin_macho_magic(m) {
                return None;
            }
            if let Some(det) = read_thin_macho_from_source(source, entry.offset, Some(entry.size), Some(fmt.clone()))
            {
                return Some(det);
            }
        }
        if !is_known_macho_cpu(slices[0].cputype) {
            return None;
        }
        let mut warn = Some("Fat Mach-O slices could not be read from byte source".to_string());
        let arch = map_macho_cpu(slices[0].cputype, &mut warn);
        return Some(DetectedContainer {
            format: fmt,
            arch,
            arch_source: "container_header",
            bits: arch.bits(),
            endian: arch.endian_str(),
            entry_va: None,
            entry_file_offset: None,
            thumb_entry: false,
            code_regions: Vec::new(),
            va_mappings: Vec::new(),
            warning: warn,
        });
    }
    if is_thin_macho_magic(magic_be) {
        return read_thin_macho_from_source(source, 0, None, None);
    }
    None
}
