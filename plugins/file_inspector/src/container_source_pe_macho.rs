//! Scatter-read PE32/32+ and Mach-O (thin 32/64 + Universal Fat) container parsers over C-ABI v3 [`ByteSource`].

use goblin::pe::characteristic as pe_char;
use hexing_plugin_sdk::ByteSource;

use crate::container::{
    BIT_WIDTH_32, BIT_WIDTH_64, ContainerInfo, ContainerKind, MAX_PE_SECTIONS, MAX_SECTIONS,
    MAX_SEGMENTS, PE_COFF_CHARS_OFF, PE_COFF_LEN, PE_COFF_OPT_SIZE_OFF, PE_DLLCHAR_DYNAMIC_BASE,
    PE_DLLCHAR_NX_COMPAT, PE_LFANEW_OFF, PE_OPT_MAGIC_32, PE_OPT_MAGIC_64, PE_SEC_CNT_UNINIT,
    PE_SEC_ENTRY_LEN, PE_SIG_LEN, ParseOptions, SectionEntry, SegmentEntry, U32_LEN, U64_LEN,
    pe_machine_name, pe_sec_perms, read_u16_endian, read_u32_endian, read_u64_endian,
    sanitize_name,
};
use crate::container_source::{push_capped_symbol, read_cstr_from_table, section_entropy_from_source};
use crate::macho_ar::{macho_cpu_name, macho_filetype_name, macho_perms};

const PE_SIG_COFF_LEN: usize = PE_SIG_LEN + PE_COFF_LEN;
const MAX_PE_OPT_HDR_BYTES: usize = 4096;
const MAX_PE_CSTR_BYTES: usize = 256;
const MAX_PE_TABLE_BYTES: usize = 64 * 1024;
const MAX_PE_IMPORT_DESCRIPTORS: usize = 128;
const MAX_PE_EXPORT_NAMES: usize = 512;
const PE_IMPORT_DESC_LEN: usize = 20;
const PE_EXPORT_DIR_MIN_LEN: usize = 40;
const PE_OPT_ENTRY_OFF: usize = 16;
const PE_OPT32_IMGBASE_OFF: usize = 28;
const PE_OPT64_IMGBASE_OFF: usize = 24;
const PE_OPT_HDRSZ_OFF: usize = 60;
const PE_OPT_DLLCHAR_OFF: usize = 70;
const PE_OPT32_NUM_RVA_OFF: usize = 92;
const PE_OPT64_NUM_RVA_OFF: usize = 108;
const PE_DATA_DIR_ENTRY_LEN: usize = 8;
const PE_ORDINAL_FLAG_32: u64 = 0x8000_0000;
const PE_ORDINAL_FLAG_64: u64 = 0x8000_0000_0000_0000;
const PE_ORDINAL_MASK: u64 = 0xFFFF;

const MACHO_MAGIC_32_BE: u32 = 0xFEED_FACE;
const MACHO_MAGIC_32_LE: u32 = 0xCEFA_EDFE;
const MACHO_MAGIC_64_BE: u32 = 0xFEED_FACF;
const MACHO_MAGIC_64_LE: u32 = 0xCFFA_EDFE;
const MACHO_MAGIC_FAT_32: u32 = 0xCAFE_BABE;
const MACHO_MAGIC_FAT_64: u32 = 0xCAFE_BABF;
const MACHO_HDR32_LEN: usize = 28;
const MACHO_HDR64_LEN: usize = 32;
const MACHO_FAT_HDR_LEN: usize = 8;
const MACHO_FAT32_ENTRY_LEN: usize = 20;
const MACHO_FAT64_ENTRY_LEN: usize = 32;
const MAX_FAT_ARCHS: usize = 32;
const MAX_FAT_ALIGN: u32 = 31;
const MAX_MACHO_CMDS: u32 = 4096;
const MAX_MACHO_CMDS_BYTES: usize = 256 * 1024;
const MAX_MACHO_SYMTAB_BYTES: usize = 256 * 1024;
const MAX_MACHO_STRTAB_BYTES: usize = 256 * 1024;

const LC_SEGMENT: u32 = 0x1;
const LC_SYMTAB: u32 = 0x2;
const LC_DYSYMTAB: u32 = 0xB;
const LC_LOAD_DYLIB: u32 = 0xC;
const LC_LOAD_DYLINKER: u32 = 0xE;
const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_MAIN: u32 = 0x8000_0028;
const MACHO_MH_PIE: u32 = 0x0020_0000;
const MACHO_S_ZEROFILL: u32 = 0x1;
const MACHO_S_GB_ZEROFILL: u32 = 0x0C;
const MACHO_S_THREAD_LOCAL_ZEROFILL: u32 = 0x12;
const FAT_OFF_FIELD: usize = 8;
const FAT32_ALIGN_FIELD: usize = 16;
const FAT64_ALIGN_FIELD: usize = 24;
const DYSYM_NLOCAL_OFF: usize = 12;
const DYSYM_IEXTDEF_OFF: usize = 16;
const DYSYM_NEXTDEF_OFF: usize = 20;
const DYSYM_IUNDEF_OFF: usize = 24;
const DYSYM_NUNDEF_OFF: usize = 28;
const SYMTAB_SYMOFF_OFF: usize = 8;
const SYMTAB_NSYMS_OFF: usize = 12;
const SYMTAB_STROFF_OFF: usize = 16;
const SYMTAB_STRSIZE_OFF: usize = 20;
const SEG_VMADDR_OFF: usize = 24;
const SEG64_VMSIZE_OFF: usize = 32;
const SEG64_FILEOFF_OFF: usize = 40;
const SEG64_FILESIZE_OFF: usize = 48;
const SEG64_INITPROT_OFF: usize = 60;
const SEG64_NSECTS_OFF: usize = 64;
const SEG32_VMSIZE_OFF: usize = 28;
const SEG32_FILEOFF_OFF: usize = 32;
const SEG32_FILESIZE_OFF: usize = 36;
const SEG32_INITPROT_OFF: usize = 44;
const SEG32_NSECTS_OFF: usize = 48;
const SEC_ADDR_OFF: usize = 32;
const SEC64_SIZE_OFF: usize = 40;
const SEC64_OFFSET_OFF: usize = 48;
const SEC64_FLAGS_OFF: usize = 64;
const SEC32_SIZE_OFF: usize = 36;
const SEC32_OFFSET_OFF: usize = 40;
const SEC32_FLAGS_OFF: usize = 56;
const MACHO_SECTION_TYPE_MASK: u32 = 0xFF;
const NLIST_TYPE_MASK: u8 = 0x0E;
const NLIST_EXT_BIT: u8 = 0x01;
const NLIST_UNDF: u8 = 0x00;
const NLIST_SECT: u8 = 0x0E;

#[derive(Default, Clone, Copy)]
struct PeDataDirs {
    export_rva: u32,
    export_size: u32,
    import_rva: u32,
    import_size: u32,
}

/// Scatter-reads PE32 / PE32+ headers, sections, entropy, and bounded imports/exports from `source`.
pub(crate) fn parse_pe_from_source(
    source: ByteSource<'_>,
    head: &[u8],
    opts: ParseOptions,
) -> ContainerInfo {
    let Some(lfanew) = read_u32_endian(head, PE_LFANEW_OFF, true).map(u64::from) else {
        return ContainerInfo::none();
    };
    let mut sig_coff = [0u8; PE_SIG_COFF_LEN];
    if source.read_exact_at(lfanew, &mut sig_coff).is_err() || &sig_coff[..PE_SIG_LEN] != b"PE\0\0" {
        return ContainerInfo::none();
    }
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Pe;
    let coff = &sig_coff[PE_SIG_LEN..];
    let machine = read_u16_endian(coff, 0, true).unwrap_or(0);
    let num_sec = read_u16_endian(coff, 2, true).unwrap_or(0) as usize;
    let opt_size = read_u16_endian(coff, PE_COFF_OPT_SIZE_OFF, true).unwrap_or(0) as usize;
    let chars = read_u16_endian(coff, PE_COFF_CHARS_OFF, true).unwrap_or(0);
    if num_sec > MAX_PE_SECTIONS {
        info.parse_warning = Some(format!(
            "PE NumberOfSections ({}) exceeds safety cap {}",
            num_sec, MAX_PE_SECTIONS
        ));
        return info;
    }
    info.arch = Some(pe_machine_name(machine).to_string());
    info.endian = Some("little");
    info.file_type = Some(if (chars & pe_char::IMAGE_FILE_DLL) != 0 {
        "PE DLL".to_string()
    } else {
        "PE Executable".to_string()
    });

    let Some(opt_off) = lfanew.checked_add(PE_SIG_COFF_LEN as u64) else {
        info.parse_warning = Some("PE optional header offset overflow".to_string());
        return info;
    };
    let (img_base, is_64, dirs) = parse_pe_opt_from_source(source, opt_off, opt_size, &mut info);
    let Some(sec_off) = opt_off.checked_add(opt_size as u64) else {
        info.parse_warning = Some("PE section table offset overflow".to_string());
        return info;
    };
    parse_pe_sections_from_source(source, sec_off, num_sec, img_base, opts, &mut info);
    if opts.parse_symbols {
        parse_pe_imports_from_source(source, &info.sections, dirs, is_64, &mut info.imports, &mut info.imports_truncated);
        parse_pe_exports_from_source(source, &info.sections, dirs, &mut info.exports, &mut info.exports_truncated);
    }
    info
}

fn parse_pe_opt_from_source(
    source: ByteSource<'_>,
    opt_off: u64,
    opt_size: usize,
    info: &mut ContainerInfo,
) -> (u64, bool, PeDataDirs) {
    let want = opt_size.min(MAX_PE_OPT_HDR_BYTES);
    let Ok(opt) = source.read_vec_at(opt_off, want, MAX_PE_OPT_HDR_BYTES) else {
        return (0, false, PeDataDirs::default());
    };
    let Some(magic) = read_u16_endian(&opt, 0, true) else {
        return (0, false, PeDataDirs::default());
    };
    if magic != PE_OPT_MAGIC_32 && magic != PE_OPT_MAGIC_64 {
        return (0, false, PeDataDirs::default());
    }
    let is_64 = magic == PE_OPT_MAGIC_64;
    info.bits = Some(if is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    let entry_rva = read_u32_endian(&opt, PE_OPT_ENTRY_OFF, true).map(u64::from);
    let img_base = if is_64 {
        read_u64_endian(&opt, PE_OPT64_IMGBASE_OFF, true)
    } else {
        read_u32_endian(&opt, PE_OPT32_IMGBASE_OFF, true).map(u64::from)
    };
    info.image_base = img_base;
    if let (Some(base), Some(rva)) = (img_base, entry_rva) {
        info.entry_point = base.checked_add(rva).map(|va| format!("0x{:x}", va));
    }
    info.pe_size_of_headers = read_u32_endian(&opt, PE_OPT_HDRSZ_OFF, true).map(u64::from);
    if let Some(dll) = read_u16_endian(&opt, PE_OPT_DLLCHAR_OFF, true) {
        info.aslr = Some((dll & PE_DLLCHAR_DYNAMIC_BASE) != 0);
        info.nx = Some((dll & PE_DLLCHAR_NX_COMPAT) != 0);
        info.is_pie = info.aslr;
    }
    let dirs = decode_pe_data_dirs(&opt, is_64);
    (img_base.unwrap_or(0), is_64, dirs)
}

fn decode_pe_data_dirs(opt: &[u8], is_64: bool) -> PeDataDirs {
    let num_rva_off = if is_64 { PE_OPT64_NUM_RVA_OFF } else { PE_OPT32_NUM_RVA_OFF };
    let num_rvas = read_u32_endian(opt, num_rva_off, true).unwrap_or(0);
    let dir0_off = num_rva_off.saturating_add(U32_LEN);
    let dir1_off = dir0_off.saturating_add(PE_DATA_DIR_ENTRY_LEN);
    let mut dirs = PeDataDirs::default();
    if num_rvas >= 1 {
        dirs.export_rva = read_u32_endian(opt, dir0_off, true).unwrap_or(0);
        dirs.export_size = read_u32_endian(opt, dir0_off + U32_LEN, true).unwrap_or(0);
    }
    if num_rvas >= 2 {
        dirs.import_rva = read_u32_endian(opt, dir1_off, true).unwrap_or(0);
        dirs.import_size = read_u32_endian(opt, dir1_off + U32_LEN, true).unwrap_or(0);
    }
    dirs
}

fn parse_pe_sections_from_source(
    source: ByteSource<'_>,
    sec_off: u64,
    num_sec: usize,
    img_base: u64,
    opts: ParseOptions,
    info: &mut ContainerInfo,
) {
    const NAME_LEN: usize = 8;
    const VSIZE_OFF: usize = 8;
    const VADDR_OFF: usize = 12;
    const RAW_SZ_OFF: usize = 16;
    const RAW_PTR_OFF: usize = 20;
    const CHARS_OFF: usize = 36;
    let capped = num_sec.min(MAX_SECTIONS);
    let table_len = capped.saturating_mul(PE_SEC_ENTRY_LEN);
    let Ok(table) = source.read_vec_at(sec_off, table_len, MAX_SECTIONS * PE_SEC_ENTRY_LEN) else {
        info.sections_truncated = num_sec > 0;
        return;
    };
    let mut ent_budget = opts.max_entropy_bytes;
    let mut ent_count = 0usize;
    let count = table.len() / PE_SEC_ENTRY_LEN;
    for i in 0..count {
        let e = &table[i * PE_SEC_ENTRY_LEN..(i + 1) * PE_SEC_ENTRY_LEN];
        let raw_name = e[..NAME_LEN].split(|&b| b == 0).next().unwrap_or(&[]);
        let name = sanitize_name(&String::from_utf8_lossy(raw_name));
        let vsize = u64::from(read_u32_endian(e, VSIZE_OFF, true).unwrap_or(0));
        let rva = u64::from(read_u32_endian(e, VADDR_OFF, true).unwrap_or(0));
        let file_size = u64::from(read_u32_endian(e, RAW_SZ_OFF, true).unwrap_or(0));
        let file_off = u64::from(read_u32_endian(e, RAW_PTR_OFF, true).unwrap_or(0));
        let chars = read_u32_endian(e, CHARS_OFF, true).unwrap_or(0);
        let is_unbacked =
            file_size == 0 || file_off == 0 || ((chars & PE_SEC_CNT_UNINIT) != 0 && file_off == 0);
        let va_raw = img_base.checked_add(rva).unwrap_or(rva);
        let entropy = if opts.compute_section_entropy && ent_count < opts.max_entropy_sections {
            let h = section_entropy_from_source(source, file_off, file_size, is_unbacked, &mut ent_budget);
            if h.is_some() {
                ent_count = ent_count.saturating_add(1);
            }
            h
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
    if num_sec > MAX_SECTIONS || count < capped {
        info.sections_truncated = true;
    }
}

fn pe_rva_to_file_offset(sections: &[SectionEntry], rva: u64) -> Option<(u64, u64)> {
    for sec in sections {
        if sec.is_unbacked {
            continue;
        }
        let sec_end = sec.rva_raw.saturating_add(sec.file_size);
        if rva >= sec.rva_raw && rva < sec_end {
            let delta = rva - sec.rva_raw;
            let file_off = sec.file_offset_raw.checked_add(delta)?;
            let avail = sec_end.saturating_sub(rva);
            return Some((file_off, avail));
        }
    }
    None
}

fn read_pe_window_at_rva(
    source: ByteSource<'_>,
    sections: &[SectionEntry],
    rva: u64,
    max_len: usize,
) -> Option<Vec<u8>> {
    let (file_off, avail) = pe_rva_to_file_offset(sections, rva)?;
    let cap = max_len.min(MAX_PE_TABLE_BYTES);
    let want = usize::try_from(avail).unwrap_or(cap).min(cap);
    if want == 0 {
        return None;
    }
    source.read_vec_at(file_off, want, cap).ok()
}

fn read_pe_cstr_at_rva(
    source: ByteSource<'_>,
    sections: &[SectionEntry],
    rva: u64,
) -> Option<String> {
    let buf = read_pe_window_at_rva(source, sections, rva, MAX_PE_CSTR_BYTES)?;
    read_cstr_from_table(&buf, 0)
        .filter(|s| !s.is_empty())
        .map(sanitize_name)
}

fn parse_pe_imports_from_source(
    source: ByteSource<'_>,
    sections: &[SectionEntry],
    dirs: PeDataDirs,
    is_64: bool,
    imports: &mut Vec<String>,
    truncated: &mut bool,
) {
    const NAME_RVA_OFF: usize = 12;
    const FIRST_THUNK_OFF: usize = 16;
    if dirs.import_rva == 0 {
        return;
    }
    let table_want = MAX_PE_IMPORT_DESCRIPTORS
        .saturating_add(1)
        .saturating_mul(PE_IMPORT_DESC_LEN);
    let Some(desc_table) =
        read_pe_window_at_rva(source, sections, u64::from(dirs.import_rva), table_want)
    else {
        return;
    };
    let mut idx = 0usize;
    while idx < MAX_PE_IMPORT_DESCRIPTORS {
        let base = idx.saturating_mul(PE_IMPORT_DESC_LEN);
        let Some(desc) = desc_table.get(base..base + PE_IMPORT_DESC_LEN) else {
            break;
        };
        let ilt_rva = read_u32_endian(desc, 0, true).unwrap_or(0);
        let name_rva = read_u32_endian(desc, NAME_RVA_OFF, true).unwrap_or(0);
        let iat_rva = read_u32_endian(desc, FIRST_THUNK_OFF, true).unwrap_or(0);
        if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
            return;
        }
        let dll = read_pe_cstr_at_rva(source, sections, u64::from(name_rva))
            .unwrap_or_else(|| "unknown.dll".to_string());
        let thunk_rva = if ilt_rva != 0 { ilt_rva } else { iat_rva };
        collect_pe_thunks(
            source,
            sections,
            &dll,
            u64::from(thunk_rva),
            is_64,
            imports,
            truncated,
        );
        idx = idx.saturating_add(1);
    }
    let probe_base = MAX_PE_IMPORT_DESCRIPTORS.saturating_mul(PE_IMPORT_DESC_LEN);
    if let Some(next_desc) = desc_table.get(probe_base..probe_base + PE_IMPORT_DESC_LEN)
        && next_desc.iter().any(|&b| b != 0)
    {
        *truncated = true;
    }
}

fn collect_pe_thunks(
    source: ByteSource<'_>,
    sections: &[SectionEntry],
    dll: &str,
    thunk_rva: u64,
    is_64: bool,
    imports: &mut Vec<String>,
    truncated: &mut bool,
) {
    let stride = if is_64 { U64_LEN } else { U32_LEN };
    let ord_flag = if is_64 { PE_ORDINAL_FLAG_64 } else { PE_ORDINAL_FLAG_32 };
    let want = MAX_PE_EXPORT_NAMES.saturating_add(1).saturating_mul(stride);
    let Some(thunk_buf) = read_pe_window_at_rva(source, sections, thunk_rva, want) else {
        return;
    };
    let mut cur = thunk_buf.as_slice();
    let mut visited = 0usize;
    while visited < MAX_PE_EXPORT_NAMES && cur.len() >= stride {
        let entry = if is_64 {
            read_u64_endian(cur, 0, true).unwrap_or(0)
        } else {
            u64::from(read_u32_endian(cur, 0, true).unwrap_or(0))
        };
        if entry == 0 {
            return;
        }
        let label = if (entry & ord_flag) != 0 {
            format!("{}!#{}", dll, entry & PE_ORDINAL_MASK)
        } else {
            let sym = read_pe_cstr_at_rva(source, sections, entry.saturating_add(2))
                .unwrap_or_else(|| format!("rva:0x{:x}", entry));
            format!("{}!{}", dll, sym)
        };
        push_capped_symbol(imports, truncated, &label);
        cur = &cur[stride..];
        visited = visited.saturating_add(1);
    }
    if cur.len() >= stride {
        let next_entry = if is_64 {
            read_u64_endian(cur, 0, true).unwrap_or(0)
        } else {
            u64::from(read_u32_endian(cur, 0, true).unwrap_or(0))
        };
        if next_entry != 0 {
            *truncated = true;
        }
    }
}

fn parse_pe_exports_from_source(
    source: ByteSource<'_>,
    sections: &[SectionEntry],
    dirs: PeDataDirs,
    exports: &mut Vec<String>,
    truncated: &mut bool,
) {
    const NUM_NAMES_OFF: usize = 24;
    const ADDR_NAMES_OFF: usize = 32;
    if dirs.export_rva == 0 {
        return;
    }
    let Some(dir) =
        read_pe_window_at_rva(source, sections, u64::from(dirs.export_rva), PE_EXPORT_DIR_MIN_LEN)
    else {
        return;
    };
    if dir.len() < PE_EXPORT_DIR_MIN_LEN {
        return;
    }
    let num_names = read_u32_endian(&dir, NUM_NAMES_OFF, true).unwrap_or(0) as usize;
    let names_rva = u64::from(read_u32_endian(&dir, ADDR_NAMES_OFF, true).unwrap_or(0));
    let count = num_names.min(MAX_PE_EXPORT_NAMES);
    let Some(names_tbl) =
        read_pe_window_at_rva(source, sections, names_rva, count.saturating_mul(U32_LEN))
    else {
        return;
    };
    for i in 0..count {
        let Some(name_rva) = read_u32_endian(&names_tbl, i.saturating_mul(U32_LEN), true) else {
            break;
        };
        if let Some(name) = read_pe_cstr_at_rva(source, sections, u64::from(name_rva)) {
            push_capped_symbol(exports, truncated, &name);
        }
    }
    if num_names > MAX_PE_EXPORT_NAMES {
        *truncated = true;
    }
}

// ---------------------------------------------------------------------------
// Mach-O 32/64 & Universal Fat Scatter-Read Parser
// ---------------------------------------------------------------------------

pub(crate) fn parse_macho_from_source(
    source: ByteSource<'_>,
    head: &[u8],
    opts: ParseOptions,
) -> ContainerInfo {
    let Some(magic_be) = read_u32_endian(head, 0, false) else {
        return ContainerInfo::none();
    };
    if matches!(magic_be, MACHO_MAGIC_FAT_32 | MACHO_MAGIC_FAT_64) {
        return parse_fat_macho_from_source(source, head, magic_be == MACHO_MAGIC_FAT_64, opts);
    }
    parse_thin_macho_from_source(source, 0, opts)
}

fn parse_fat_macho_from_source(
    source: ByteSource<'_>,
    head: &[u8],
    is_fat64: bool,
    opts: ParseOptions,
) -> ContainerInfo {
    let nfat = read_u32_endian(head, U32_LEN, false).unwrap_or(0) as usize;
    if nfat == 0 || nfat > MAX_FAT_ARCHS {
        return ContainerInfo::none();
    }
    let entry_len = if is_fat64 { MACHO_FAT64_ENTRY_LEN } else { MACHO_FAT32_ENTRY_LEN };
    let fat_hdr_end = (MACHO_FAT_HDR_LEN + nfat * entry_len) as u64;
    let Ok(entries_buf) = source.read_vec_at(
        MACHO_FAT_HDR_LEN as u64,
        nfat * entry_len,
        MAX_FAT_ARCHS * MACHO_FAT64_ENTRY_LEN,
    ) else {
        return ContainerInfo::none();
    };
    let mut arches = Vec::new();
    let mut first_arch_off: Option<u64> = None;
    for i in 0..(entries_buf.len() / entry_len) {
        let e = &entries_buf[i * entry_len..(i + 1) * entry_len];
        let cputype = read_u32_endian(e, 0, false).unwrap_or(0);
        let (off, align) = if is_fat64 {
            (
                read_u64_endian(e, FAT_OFF_FIELD, false).unwrap_or(0),
                read_u32_endian(e, FAT64_ALIGN_FIELD, false).unwrap_or(0),
            )
        } else {
            (
                u64::from(read_u32_endian(e, FAT_OFF_FIELD, false).unwrap_or(0)),
                read_u32_endian(e, FAT32_ALIGN_FIELD, false).unwrap_or(0),
            )
        };
        if off < fat_hdr_end || align > MAX_FAT_ALIGN {
            continue;
        }
        arches.push(macho_cpu_name(cputype).to_string());
        if first_arch_off.is_none() && probe_thin_macho_magic(source, off) {
            first_arch_off = Some(off);
        }
    }
    let Some(arch_off) = first_arch_off else {
        return ContainerInfo::none();
    };
    let mut info = parse_thin_macho_from_source(source, arch_off, opts);
    if !arches.is_empty() {
        info.file_type = Some(format!("Mach-O Universal [{}]", arches.join(", ")));
    }
    info
}

fn probe_thin_macho_magic(source: ByteSource<'_>, off: u64) -> bool {
    let mut m = [0u8; U32_LEN];
    if source.read_exact_at(off, &mut m).is_err() {
        return false;
    }
    let magic = u32::from_be_bytes(m);
    matches!(
        magic,
        MACHO_MAGIC_32_BE | MACHO_MAGIC_32_LE | MACHO_MAGIC_64_BE | MACHO_MAGIC_64_LE
    )
}

#[derive(Clone, Copy)]
struct MachoCtx {
    arch_off: u64,
    is_64: bool,
    is_le: bool,
}

fn parse_thin_macho_from_source(
    source: ByteSource<'_>,
    arch_off: u64,
    opts: ParseOptions,
) -> ContainerInfo {
    const CPUTYPE_OFF: usize = 4;
    const FILETYPE_OFF: usize = 12;
    const NCMDS_OFF: usize = 16;
    const SIZEOFCMDS_OFF: usize = 20;
    const FLAGS_OFF: usize = 24;
    let Ok(hdr) = source.read_vec_at(arch_off, MACHO_HDR64_LEN, MACHO_HDR64_LEN) else {
        return ContainerInfo::none();
    };
    let got = hdr.len();
    if got < MACHO_HDR32_LEN {
        return ContainerInfo::none();
    }
    let magic_be = read_u32_endian(&hdr, 0, false).unwrap_or(0);
    let (is_64, is_le) = match magic_be {
        MACHO_MAGIC_32_BE => (false, false),
        MACHO_MAGIC_32_LE => (false, true),
        MACHO_MAGIC_64_BE => (true, false),
        MACHO_MAGIC_64_LE => (true, true),
        _ => return ContainerInfo::none(),
    };
    let hdr_len = if is_64 { MACHO_HDR64_LEN } else { MACHO_HDR32_LEN };
    if got < hdr_len {
        return ContainerInfo::none();
    }
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::MachO;
    let cputype = read_u32_endian(&hdr, CPUTYPE_OFF, is_le).unwrap_or(0);
    let filetype = read_u32_endian(&hdr, FILETYPE_OFF, is_le).unwrap_or(0);
    let ncmds = read_u32_endian(&hdr, NCMDS_OFF, is_le).unwrap_or(0);
    let sizeofcmds = read_u32_endian(&hdr, SIZEOFCMDS_OFF, is_le).unwrap_or(0) as usize;
    let flags = read_u32_endian(&hdr, FLAGS_OFF, is_le).unwrap_or(0);
    info.arch = Some(macho_cpu_name(cputype).to_string());
    info.bits = Some(if is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    info.endian = Some(if is_le { "little" } else { "big" });
    info.file_type = Some(macho_filetype_name(filetype).to_string());
    let is_pie = (flags & MACHO_MH_PIE) != 0;
    info.is_pie = Some(is_pie);
    info.aslr = Some(is_pie);
    if ncmds > MAX_MACHO_CMDS {
        info.parse_warning = Some(format!(
            "Mach-O ncmds ({}) exceeds safety cap {}",
            ncmds, MAX_MACHO_CMDS
        ));
        return info;
    }
    let ctx = MachoCtx { arch_off, is_64, is_le };
    if let Some(cmds_buf) = read_macho_commands_buf(source, arch_off, hdr_len, sizeofcmds, &mut info) {
        parse_macho_load_commands(source, ctx, &cmds_buf, ncmds as usize, opts, &mut info);
    }
    info
}

fn read_macho_commands_buf(
    source: ByteSource<'_>,
    arch_off: u64,
    hdr_len: usize,
    sizeofcmds: usize,
    info: &mut ContainerInfo,
) -> Option<Vec<u8>> {
    let cmds_off = arch_off.checked_add(hdr_len as u64)?;
    if sizeofcmds > MAX_MACHO_CMDS_BYTES {
        info.parse_warning = Some(format!(
            "Mach-O load commands ({} B) truncated to safety cap {} B",
            sizeofcmds, MAX_MACHO_CMDS_BYTES
        ));
    }
    let want = sizeofcmds.min(MAX_MACHO_CMDS_BYTES);
    match source.read_vec_at(cmds_off, want, MAX_MACHO_CMDS_BYTES) {
        Ok(buf) => Some(buf),
        Err(_) => {
            info.parse_warning = Some("Mach-O load commands unreadable".to_string());
            None
        }
    }
}

fn parse_macho_load_commands(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    cmds_buf: &[u8],
    ncmds: usize,
    opts: ParseOptions,
    info: &mut ContainerInfo,
) {
    const LC_HDR_LEN: usize = 8;
    let mut off = 0usize;
    let mut text_vmaddr: Option<u64> = None;
    let mut main_entryoff: Option<u64> = None;
    let mut symtab_cmd: Option<(u32, u32, u32, u32)> = None;
    let mut dysym_ranges: Option<MachoDysymRanges> = None;
    let mut dylib_imports: Vec<String> = Vec::new();
    let mut ent_budget = opts.max_entropy_bytes;
    let mut ent_count = 0usize;

    for _ in 0..ncmds {
        if off.saturating_add(LC_HDR_LEN) > cmds_buf.len() {
            break;
        }
        let cmd = read_u32_endian(cmds_buf, off, ctx.is_le).unwrap_or(0);
        let cmdsize = read_u32_endian(cmds_buf, off + U32_LEN, ctx.is_le).unwrap_or(0) as usize;
        if cmdsize < LC_HDR_LEN || off.saturating_add(cmdsize) > cmds_buf.len() {
            break;
        }
        let lc = &cmds_buf[off..off + cmdsize];
        match cmd {
            LC_SEGMENT | LC_SEGMENT_64 => {
                let seg_text = parse_macho_segment_lc(
                    source, ctx, lc, cmd == LC_SEGMENT_64, opts, &mut ent_budget, &mut ent_count, info,
                );
                text_vmaddr = text_vmaddr.or(seg_text);
            }
            LC_MAIN => main_entryoff = read_u64_endian(lc, LC_HDR_LEN, ctx.is_le),
            LC_LOAD_DYLINKER if info.interpreter.is_none() => {
                info.interpreter = parse_macho_lc_str(lc, LC_HDR_LEN, ctx.is_le);
            }
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
                if let Some(name) = parse_macho_lc_str(lc, LC_HDR_LEN, ctx.is_le) {
                    dylib_imports.push(name);
                }
            }
            LC_SYMTAB => symtab_cmd = decode_macho_symtab_cmd(lc, ctx.is_le),
            LC_DYSYMTAB => {
                info.is_stripped =
                    Some(read_u32_endian(lc, DYSYM_NLOCAL_OFF, ctx.is_le).unwrap_or(0) == 0);
                dysym_ranges = decode_macho_dysym_ranges(lc, ctx.is_le);
            }
            _ => {}
        }
        off = off.saturating_add(cmdsize);
    }

    finalize_macho_entry_and_symbols(
        source,
        ctx,
        text_vmaddr,
        main_entryoff,
        symtab_cmd,
        dysym_ranges,
        dylib_imports,
        opts.parse_symbols,
        info,
    );
}

#[derive(Clone, Copy)]
struct MachoDysymRanges {
    iextdefsym: u32,
    nextdefsym: u32,
    iundefsym: u32,
    nundefsym: u32,
}

fn decode_macho_dysym_ranges(lc: &[u8], is_le: bool) -> Option<MachoDysymRanges> {
    Some(MachoDysymRanges {
        iextdefsym: read_u32_endian(lc, DYSYM_IEXTDEF_OFF, is_le)?,
        nextdefsym: read_u32_endian(lc, DYSYM_NEXTDEF_OFF, is_le)?,
        iundefsym: read_u32_endian(lc, DYSYM_IUNDEF_OFF, is_le)?,
        nundefsym: read_u32_endian(lc, DYSYM_NUNDEF_OFF, is_le)?,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_macho_entry_and_symbols(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    text_vmaddr: Option<u64>,
    main_entryoff: Option<u64>,
    symtab_cmd: Option<(u32, u32, u32, u32)>,
    dysym_ranges: Option<MachoDysymRanges>,
    dylib_imports: Vec<String>,
    parse_symbols: bool,
    info: &mut ContainerInfo,
) {
    if let Some(base) = text_vmaddr {
        info.image_base = Some(base);
        if let Some(entryoff) = main_entryoff
            && let Some(va) = base.checked_add(entryoff)
        {
            info.entry_point = Some(format!("0x{:x}", va));
        }
    }
    if !parse_symbols {
        return;
    }
    if let Some((symoff, nsyms, stroff, strsize)) = symtab_cmd {
        parse_macho_symtab_from_source(
            source,
            ctx,
            symoff,
            nsyms,
            stroff,
            strsize,
            dysym_ranges,
            info,
        );
    }
    if info.imports.is_empty() {
        for dylib in dylib_imports {
            push_capped_symbol(&mut info.imports, &mut info.imports_truncated, &dylib);
        }
    }
}

fn parse_macho_lc_str(lc: &[u8], off_field: usize, is_le: bool) -> Option<String> {
    let str_off = read_u32_endian(lc, off_field, is_le)? as usize;
    read_cstr_from_table(lc, str_off)
        .filter(|s| !s.is_empty())
        .map(sanitize_name)
}

fn decode_macho_symtab_cmd(lc: &[u8], is_le: bool) -> Option<(u32, u32, u32, u32)> {
    Some((
        read_u32_endian(lc, SYMTAB_SYMOFF_OFF, is_le)?,
        read_u32_endian(lc, SYMTAB_NSYMS_OFF, is_le)?,
        read_u32_endian(lc, SYMTAB_STROFF_OFF, is_le)?,
        read_u32_endian(lc, SYMTAB_STRSIZE_OFF, is_le)?,
    ))
}

fn decode_macho_seg_fields(lc: &[u8], is_64: bool, is_le: bool) -> (u64, u64, u64, u64, u32, usize) {
    if is_64 {
        (
            read_u64_endian(lc, SEG_VMADDR_OFF, is_le).unwrap_or(0),
            read_u64_endian(lc, SEG64_VMSIZE_OFF, is_le).unwrap_or(0),
            read_u64_endian(lc, SEG64_FILEOFF_OFF, is_le).unwrap_or(0),
            read_u64_endian(lc, SEG64_FILESIZE_OFF, is_le).unwrap_or(0),
            read_u32_endian(lc, SEG64_INITPROT_OFF, is_le).unwrap_or(0),
            read_u32_endian(lc, SEG64_NSECTS_OFF, is_le).unwrap_or(0) as usize,
        )
    } else {
        (
            u64::from(read_u32_endian(lc, SEG_VMADDR_OFF, is_le).unwrap_or(0)),
            u64::from(read_u32_endian(lc, SEG32_VMSIZE_OFF, is_le).unwrap_or(0)),
            u64::from(read_u32_endian(lc, SEG32_FILEOFF_OFF, is_le).unwrap_or(0)),
            u64::from(read_u32_endian(lc, SEG32_FILESIZE_OFF, is_le).unwrap_or(0)),
            read_u32_endian(lc, SEG32_INITPROT_OFF, is_le).unwrap_or(0),
            read_u32_endian(lc, SEG32_NSECTS_OFF, is_le).unwrap_or(0) as usize,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_macho_segment_lc(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    lc: &[u8],
    is_64: bool,
    opts: ParseOptions,
    ent_budget: &mut usize,
    ent_count: &mut usize,
    info: &mut ContainerInfo,
) -> Option<u64> {
    const SEG_NAME_OFF: usize = 8;
    const SEG_NAME_LEN: usize = 16;
    const SEG32_HDR_LEN: usize = 56;
    const SEG64_HDR_LEN: usize = 72;
    const SEC32_LEN: usize = 68;
    const SEC64_LEN: usize = 80;
    let hdr_len = if is_64 { SEG64_HDR_LEN } else { SEG32_HDR_LEN };
    if lc.len() < hdr_len {
        return None;
    }
    let raw_name = lc[SEG_NAME_OFF..SEG_NAME_OFF + SEG_NAME_LEN]
        .split(|&b| b == 0)
        .next()
        .unwrap_or(&[]);
    let segname = sanitize_name(&String::from_utf8_lossy(raw_name));
    let (vmaddr, vmsize, fileoff, filesize, initprot, nsects) = decode_macho_seg_fields(lc, is_64, ctx.is_le);
    let abs_fileoff = ctx.arch_off.saturating_add(fileoff);
    if info.segments.len() < MAX_SEGMENTS {
        info.segments.push(SegmentEntry {
            kind: segname.clone(),
            file_offset: format!("0x{:x}", abs_fileoff),
            file_offset_raw: abs_fileoff,
            file_size: filesize,
            va: format!("0x{:x}", vmaddr),
            va_raw: vmaddr,
            vsize: vmsize,
            perms: macho_perms(initprot),
        });
    } else {
        info.segments_truncated = true;
    }
    let sec_stride = if is_64 { SEC64_LEN } else { SEC32_LEN };
    let sec_perms = macho_perms(initprot);
    for i in 0..nsects {
        let base = hdr_len.saturating_add(i.saturating_mul(sec_stride));
        let Some(sec_bytes) = lc.get(base..base + sec_stride) else {
            break;
        };
        if info.sections.len() >= MAX_SECTIONS {
            info.sections_truncated = true;
            break;
        }
        push_macho_section(
            source,
            ctx,
            sec_bytes,
            is_64,
            &segname,
            &sec_perms,
            opts,
            ent_budget,
            ent_count,
            info,
        );
    }
    (segname == "__TEXT").then_some(vmaddr)
}

#[allow(clippy::too_many_arguments)]
fn push_macho_section(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    sec: &[u8],
    is_64: bool,
    segname: &str,
    perms: &str,
    opts: ParseOptions,
    ent_budget: &mut usize,
    ent_count: &mut usize,
    info: &mut ContainerInfo,
) {
    const NAME_LEN: usize = 16;
    let raw_sect = sec[..NAME_LEN].split(|&b| b == 0).next().unwrap_or(&[]);
    let sectname = sanitize_name(&String::from_utf8_lossy(raw_sect));
    let (addr, size, offset, flags) = if is_64 {
        (
            read_u64_endian(sec, SEC_ADDR_OFF, ctx.is_le).unwrap_or(0),
            read_u64_endian(sec, SEC64_SIZE_OFF, ctx.is_le).unwrap_or(0),
            u64::from(read_u32_endian(sec, SEC64_OFFSET_OFF, ctx.is_le).unwrap_or(0)),
            read_u32_endian(sec, SEC64_FLAGS_OFF, ctx.is_le).unwrap_or(0),
        )
    } else {
        (
            u64::from(read_u32_endian(sec, SEC_ADDR_OFF, ctx.is_le).unwrap_or(0)),
            u64::from(read_u32_endian(sec, SEC32_SIZE_OFF, ctx.is_le).unwrap_or(0)),
            u64::from(read_u32_endian(sec, SEC32_OFFSET_OFF, ctx.is_le).unwrap_or(0)),
            read_u32_endian(sec, SEC32_FLAGS_OFF, ctx.is_le).unwrap_or(0),
        )
    };
    let stype = flags & MACHO_SECTION_TYPE_MASK;
    let is_zerofill = matches!(
        stype,
        MACHO_S_ZEROFILL | MACHO_S_GB_ZEROFILL | MACHO_S_THREAD_LOCAL_ZEROFILL
    );
    let is_unbacked = is_zerofill || offset == 0 || size == 0;
    let file_size = if is_unbacked { 0 } else { size };
    let abs_off = if offset == 0 {
        0
    } else {
        ctx.arch_off.saturating_add(offset)
    };
    let entropy = if opts.compute_section_entropy && *ent_count < opts.max_entropy_sections {
        let h = section_entropy_from_source(source, abs_off, file_size, is_unbacked, ent_budget);
        if h.is_some() {
            *ent_count = ent_count.saturating_add(1);
        }
        h
    } else {
        None
    };
    info.sections.push(SectionEntry {
        name: sanitize_name(&format!("{},{}", segname, sectname)),
        file_offset: format!("0x{:x}", abs_off),
        file_offset_raw: abs_off,
        file_size,
        va: format!("0x{:x}", addr),
        va_raw: addr,
        rva_raw: 0,
        vsize: size,
        perms: perms.to_string(),
        entropy,
        is_unbacked,
        is_alloc: true,
    });
}

#[allow(clippy::too_many_arguments)]
fn scan_macho_nlist_range(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    abs_symoff: u64,
    abs_stroff: u64,
    strsize: u32,
    start_idx: u32,
    count_syms: u32,
    strs: &[u8],
    info: &mut ContainerInfo,
) {
    const NLIST32_LEN: usize = 12;
    const NLIST64_LEN: usize = 16;
    const N_TYPE_OFF: usize = 4;
    if count_syms == 0 {
        return;
    }
    let stride = if ctx.is_64 { NLIST64_LEN } else { NLIST32_LEN };
    let Some(range_off) = abs_symoff.checked_add(u64::from(start_idx).saturating_mul(stride as u64))
    else {
        return;
    };
    let max_entries = MAX_MACHO_SYMTAB_BYTES / stride;
    let capped = (count_syms as usize).min(max_entries);
    if (count_syms as usize) > max_entries {
        info.imports_truncated = true;
        info.exports_truncated = true;
    }
    let Ok(syms) = source.read_vec_at(range_off, capped.saturating_mul(stride), MAX_MACHO_SYMTAB_BYTES)
    else {
        return;
    };
    let count = syms.len() / stride;
    for i in 0..count {
        let e = &syms[i * stride..(i + 1) * stride];
        let strx = read_u32_endian(e, 0, ctx.is_le).unwrap_or(0) as usize;
        let n_type = e[N_TYPE_OFF];
        if (n_type & NLIST_EXT_BIT) == 0 {
            continue;
        }
        let name_owned = if strx < strs.len() {
            read_cstr_from_table(strs, strx).map(str::to_string)
        } else if (strx as u64) < u64::from(strsize) {
            abs_stroff
                .checked_add(strx as u64)
                .and_then(|o| source.read_vec_at(o, MAX_PE_CSTR_BYTES, MAX_PE_CSTR_BYTES).ok())
                .and_then(|b| read_cstr_from_table(&b, 0).map(str::to_string))
        } else {
            None
        };
        let Some(name) = name_owned.filter(|s| !s.is_empty()) else {
            continue;
        };
        let kind = n_type & NLIST_TYPE_MASK;
        if kind == NLIST_UNDF {
            push_capped_symbol(&mut info.imports, &mut info.imports_truncated, &name);
        } else if kind == NLIST_SECT {
            push_capped_symbol(&mut info.exports, &mut info.exports_truncated, &name);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_macho_symtab_from_source(
    source: ByteSource<'_>,
    ctx: MachoCtx,
    symoff: u32,
    nsyms: u32,
    stroff: u32,
    strsize: u32,
    dysym: Option<MachoDysymRanges>,
    info: &mut ContainerInfo,
) {
    if nsyms == 0 || strsize == 0 {
        return;
    }
    let Some(abs_symoff) = ctx.arch_off.checked_add(u64::from(symoff)) else {
        return;
    };
    let Some(abs_stroff) = ctx.arch_off.checked_add(u64::from(stroff)) else {
        return;
    };
    let str_bytes = (strsize as usize).min(MAX_MACHO_STRTAB_BYTES);
    let Ok(strs) = source.read_vec_at(abs_stroff, str_bytes, MAX_MACHO_STRTAB_BYTES) else {
        return;
    };
    if let Some(d) = dysym
        && (d.nextdefsym > 0 || d.nundefsym > 0)
    {
        let ext_cnt = d.nextdefsym.min(nsyms.saturating_sub(d.iextdefsym));
        let und_cnt = d.nundefsym.min(nsyms.saturating_sub(d.iundefsym));
        scan_macho_nlist_range(
            source, ctx, abs_symoff, abs_stroff, strsize, d.iextdefsym, ext_cnt, &strs, info,
        );
        scan_macho_nlist_range(
            source, ctx, abs_symoff, abs_stroff, strsize, d.iundefsym, und_cnt, &strs, info,
        );
        return;
    }
    scan_macho_nlist_range(source, ctx, abs_symoff, abs_stroff, strsize, 0, nsyms, &strs, info);
}
