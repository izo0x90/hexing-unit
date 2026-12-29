//! Scatter-read ELF32/64 and Unix `ar` container parsers over C-ABI v3 [`ByteSource`].
//!
//! Reads only header, program-header, section-header, dynamic, and symbol tables via
//! bounded positional `read_at` calls so 10 GiB-scale binaries parse completely with
//! bounded RAM and zero 1 MiB truncation.

use goblin::elf::header as elf_hdr;
use goblin::elf::program_header as elf_ph;
use goblin::elf::section_header as elf_sh;
use hexing_plugin_sdk::{ByteSource, ByteSourceError};

use crate::container::{
    BIT_WIDTH_32, BIT_WIDTH_64, ContainerInfo, ContainerKind, ELF_CLASS_32, ELF_CLASS_64,
    ELF_CLASS_OFFSET, ELF_DATA_BE, ELF_DATA_LE, ELF_DATA_OFFSET, ELF_DF_1_NOW, ELF_DF_BIND_NOW,
    ELF_DYNAMIC_BIND_NOW, ELF_DYNAMIC_FLAGS, ELF_DYNAMIC_FLAGS_1, ELF_MIN_HEADER_LEN,
    ELF_PT_GNU_RELRO, ELF_PT_GNU_STACK, ELF64_HEADER_LEN, MAX_ARCHIVE_MEMBERS, MAX_ELF_PHNUM,
    MAX_ELF_SHNUM, MAX_SECTIONS, MAX_SEGMENTS, MAX_SYMBOLS, ParseOptions, SectionEntry,
    PERMS_LEN, SegmentEntry, U32_LEN, elf_machine_name, elf_ph_perms, elf_pt_name, elf_type_name,
    parse_container_with_options, read_u16_endian, read_u32_endian, read_u64_endian, sanitize_name,
};
use crate::container_source_pe_macho::{parse_macho_from_source, parse_pe_from_source};
use crate::entropy::entropy_from_histogram_raw;
use crate::macho_ar::is_macho_magic;

const SOURCE_HEAD_PROBE_LEN: usize = 64;
const SMALL_FILE_FAST_PATH_BYTES: u64 = 256 * 1024;
const ENTROPY_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const BYTE_HIST_LEN: usize = 256;

const ELF_PN_XNUM: u16 = 0xFFFF;
const ELF_SHN_XINDEX: u16 = 0xFFFF;
const ELF_SHN_UNDEF: u16 = 0;
const ELF32_PHDR_MIN_SIZE: usize = 32;
const ELF64_PHDR_MIN_SIZE: usize = 56;
const ELF32_SHDR_MIN_SIZE: usize = 40;
const ELF64_SHDR_MIN_SIZE: usize = 64;
const ELF32_SYM_MIN_SIZE: usize = 16;
const ELF64_SYM_MIN_SIZE: usize = 24;
const ELF32_DYN_SIZE: usize = 8;
const ELF64_DYN_SIZE: usize = 16;
const ELF_STB_GLOBAL: u8 = 1;
const ELF_STB_WEAK: u8 = 2;
const ELF_BIND_SHIFT: u8 = 4;

const MAX_PHDR_TABLE_BYTES: usize = 256 * 1024;
const MAX_SHDR_TABLE_BYTES: usize = 1024 * 1024;
const MAX_STRTAB_BYTES: usize = 512 * 1024;
const MAX_DYNSYM_BYTES: usize = 512 * 1024;
const MAX_DYNAMIC_BYTES: usize = 64 * 1024;
const MAX_INTERP_BYTES: usize = 512;

const AR_MAGIC_LEN: usize = 8;
const AR_HDR_LEN: usize = 60;
const AR_NAME_LEN: usize = 16;
const AR_SIZE_OFF: usize = 48;
const AR_SIZE_END: usize = 58;
const AR_FMAG_OFF: usize = 58;
const MAX_AR_HEADERS_VISITED: usize = 512;

/// Parses container metadata using C-ABI v3 [`ByteSource`] random access when available,
/// falling back cleanly to `fallback_bytes` when no byte source is attached.
pub fn parse_container_from_source(
    source: ByteSource<'_>,
    fallback_bytes: &[u8],
    slice_offset: u64,
    opts: ParseOptions,
) -> ContainerInfo {
    if !source.is_available() {
        return parse_container_with_options(fallback_bytes, opts);
    }
    let total_len = source.total_len();
    if slice_offset == 0
        && total_len <= SMALL_FILE_FAST_PATH_BYTES
        && fallback_bytes.len() as u64 >= total_len
    {
        return parse_container_with_options(fallback_bytes, opts);
    }
    let head = match source.read_vec_at(0, SOURCE_HEAD_PROBE_LEN, SOURCE_HEAD_PROBE_LEN) {
        Ok(buf) => buf,
        Err(_) => {
            return if slice_offset == 0 {
                parse_container_with_options(fallback_bytes, opts)
            } else {
                ContainerInfo::none()
            };
        }
    };
    if head.starts_with(b"\x7FELF") {
        return parse_elf_from_source(source, &head, opts);
    }
    if head.starts_with(b"MZ") {
        return parse_pe_from_source(source, &head, opts);
    }
    if is_macho_magic(&head) {
        return parse_macho_from_source(source, &head, opts);
    }
    if head.starts_with(b"!<arch>\n") {
        return parse_ar_from_source(source);
    }
    ContainerInfo::none()
}

/// Computes Shannon entropy of a section `[offset, offset + size)` via bounded chunked
/// reads from `source`, deducting bytes from `budget` and stopping cleanly on budget exhaustion.
pub(crate) fn section_entropy_from_source(
    source: ByteSource<'_>,
    offset: u64,
    size: u64,
    is_unbacked: bool,
    budget: &mut usize,
) -> Option<f64> {
    if is_unbacked || size == 0 || *budget == 0 {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    if len > *budget {
        return None;
    }
    let total_len = source.total_len();
    let end = offset.checked_add(size)?;
    if end > total_len {
        return None;
    }
    let mut counts = [0u64; BYTE_HIST_LEN];
    let mut buf = vec![0u8; len.min(ENTROPY_STREAM_CHUNK_BYTES)];
    let mut pos = offset;
    let mut remaining = len;
    let mut read_total = 0usize;
    while remaining > 0 {
        let want = remaining.min(buf.len());
        match source.read_at(pos, &mut buf[..want]) {
            Ok(0) => return None,
            Ok(n) => {
                for &b in &buf[..n] {
                    counts[b as usize] += 1;
                }
                pos = pos.checked_add(n as u64)?;
                remaining = remaining.saturating_sub(n);
                read_total = read_total.saturating_add(n);
            }
            Err(ByteSourceError::BudgetExceeded) | Err(_) => return None,
        }
    }
    *budget = budget.saturating_sub(read_total);
    Some(entropy_from_histogram_raw(&counts, read_total))
}

#[derive(Clone, Copy)]
struct RawElfShdr {
    sh_name: u32,
    sh_type: u32,
    sh_flags: u64,
    sh_addr: u64,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_info: u32,
    sh_entsize: u64,
}

#[derive(Clone, Copy)]
struct RawElfPhdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
}

#[derive(Clone, Copy)]
struct ElfLayout {
    is_64: bool,
    is_le: bool,
    phoff: u64,
    phentsize: usize,
    phnum: usize,
    shoff: u64,
    shentsize: usize,
    shnum: usize,
    shstrndx: usize,
}

fn parse_elf_from_source(source: ByteSource<'_>, head: &[u8], opts: ParseOptions) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Elf;
    let layout = match parse_elf_layout(source, head, &mut info) {
        Ok(l) => l,
        Err(warn) => {
            info.parse_warning = Some(warn);
            return info;
        }
    };
    let mut warnings = Vec::new();
    let (phdrs, ph_warn) = read_elf_phdrs(source, layout);
    if let Some(w) = ph_warn {
        warnings.push(w);
    }
    populate_elf_phdrs_from_source(source, layout, &phdrs, &mut info);

    let (shdrs, sh_warn) = read_elf_shdrs(source, layout);
    if let Some(w) = sh_warn {
        warnings.push(w);
    }
    populate_elf_shdrs_from_source(source, layout, &shdrs, opts, &mut info);

    if !warnings.is_empty() {
        info.parse_warning = Some(warnings.join("; "));
    }
    info
}

fn parse_elf_layout(
    source: ByteSource<'_>,
    head: &[u8],
    info: &mut ContainerInfo,
) -> Result<ElfLayout, String> {
    if head.len() < ELF_MIN_HEADER_LEN {
        return Err("ELF header truncated (<52 bytes)".to_string());
    }
    let class = head[ELF_CLASS_OFFSET];
    let data = head[ELF_DATA_OFFSET];
    let is_le = match data {
        ELF_DATA_LE => true,
        ELF_DATA_BE => false,
        _ => return Err(format!("Unsupported ELF endianness byte 0x{:02x}", data)),
    };
    let is_64 = match class {
        ELF_CLASS_32 => false,
        ELF_CLASS_64 => true,
        _ => return Err(format!("Unsupported ELF class byte 0x{:02x}", class)),
    };
    if is_64 && head.len() < ELF64_HEADER_LEN {
        return Err("ELF64 header truncated (<64 bytes)".to_string());
    }
    let hdr = goblin::elf::Elf::parse_header(head)
        .map_err(|_| "Malformed ELF header".to_string())?;
    apply_elf_header_fields(&hdr, is_64, is_le, info);
    resolve_elf_extended_counts(source, &hdr, is_64, is_le)
}

fn apply_elf_header_fields(hdr: &elf_hdr::Header, is_64: bool, is_le: bool, info: &mut ContainerInfo) {
    info.arch = Some(elf_machine_name(hdr.e_machine).to_string());
    info.bits = Some(if is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    info.endian = Some(if is_le { "little" } else { "big" });
    info.file_type = Some(elf_type_name(hdr.e_type).to_string());
    info.entry_point = Some(format!("0x{:x}", hdr.e_entry));
    let is_pie = hdr.e_type == elf_hdr::ET_DYN;
    info.is_pie = Some(is_pie);
    info.aslr = Some(is_pie);
}

fn resolve_elf_extended_counts(
    source: ByteSource<'_>,
    hdr: &elf_hdr::Header,
    is_64: bool,
    is_le: bool,
) -> Result<ElfLayout, String> {
    let min_ph = if is_64 { ELF64_PHDR_MIN_SIZE } else { ELF32_PHDR_MIN_SIZE };
    let min_sh = if is_64 { ELF64_SHDR_MIN_SIZE } else { ELF32_SHDR_MIN_SIZE };
    let phentsize = hdr.e_phentsize as usize;
    let shentsize = hdr.e_shentsize as usize;
    let mut phnum = hdr.e_phnum as usize;
    let mut shnum = hdr.e_shnum as usize;
    let mut shstrndx = hdr.e_shstrndx as usize;

    let need_sh0 = hdr.e_shoff != 0
        && shentsize >= min_sh
        && (hdr.e_shnum == 0 || hdr.e_phnum == ELF_PN_XNUM || hdr.e_shstrndx == ELF_SHN_XINDEX);
    if need_sh0
        && let Ok(sh0_buf) = source.read_vec_at(hdr.e_shoff, min_sh, min_sh)
        && let Some(sh0) = decode_elf_shdr(&sh0_buf, is_64, is_le)
    {
        if hdr.e_shnum == 0 {
            shnum = usize::try_from(sh0.sh_size).unwrap_or(usize::MAX);
        }
        if hdr.e_phnum == ELF_PN_XNUM {
            phnum = sh0.sh_info as usize;
        }
        if hdr.e_shstrndx == ELF_SHN_XINDEX {
            shstrndx = sh0.sh_link as usize;
        }
    }
    if phnum > MAX_ELF_PHNUM {
        return Err(format!("ELF e_phnum ({}) exceeds safety cap {}", phnum, MAX_ELF_PHNUM));
    }
    if shnum > MAX_ELF_SHNUM {
        return Err(format!("ELF e_shnum ({}) exceeds safety cap {}", shnum, MAX_ELF_SHNUM));
    }
    if phnum > 0 && phentsize < min_ph {
        return Err(format!("ELF e_phentsize ({}) smaller than minimum {}", phentsize, min_ph));
    }
    if shnum > 0 && shentsize < min_sh {
        return Err(format!("ELF e_shentsize ({}) smaller than minimum {}", shentsize, min_sh));
    }
    Ok(ElfLayout {
        is_64,
        is_le,
        phoff: hdr.e_phoff,
        phentsize,
        phnum,
        shoff: hdr.e_shoff,
        shentsize,
        shnum,
        shstrndx,
    })
}

fn read_elf_phdrs(source: ByteSource<'_>, layout: ElfLayout) -> (Vec<RawElfPhdr>, Option<String>) {
    if layout.phnum == 0 || layout.phoff == 0 {
        return (Vec::new(), None);
    }
    let Some(table_bytes) = layout.phnum.checked_mul(layout.phentsize) else {
        return (Vec::new(), Some("ELF program header table size overflow".to_string()));
    };
    let read_len = table_bytes.min(MAX_PHDR_TABLE_BYTES);
    let raw = match source.read_vec_at(layout.phoff, read_len, MAX_PHDR_TABLE_BYTES) {
        Ok(b) => b,
        Err(ByteSourceError::BudgetExceeded) => {
            return (Vec::new(), Some("Program header read exceeded byte-source budget".to_string()));
        }
        Err(_) => return (Vec::new(), Some("Program headers unreadable or truncated".to_string())),
    };
    let count = raw.len() / layout.phentsize;
    let mut phdrs = Vec::with_capacity(count);
    for idx in 0..count {
        let base = idx.saturating_mul(layout.phentsize);
        if let Some(ph) = decode_elf_phdr(&raw[base..base + layout.phentsize], layout.is_64, layout.is_le) {
            phdrs.push(ph);
        }
    }
    let warn = (count < layout.phnum).then(|| "ELF program headers partially truncated".to_string());
    (phdrs, warn)
}

fn decode_elf_phdr(buf: &[u8], is_64: bool, is_le: bool) -> Option<RawElfPhdr> {
    const P64_FLAGS_OFF: usize = 4;
    const P64_OFFSET_OFF: usize = 8;
    const P64_VADDR_OFF: usize = 16;
    const P64_FILESZ_OFF: usize = 32;
    const P64_MEMSZ_OFF: usize = 40;
    const P32_OFFSET_OFF: usize = 4;
    const P32_VADDR_OFF: usize = 8;
    const P32_FILESZ_OFF: usize = 16;
    const P32_MEMSZ_OFF: usize = 20;
    const P32_FLAGS_OFF: usize = 24;
    if is_64 {
        Some(RawElfPhdr {
            p_type: read_u32_endian(buf, 0, is_le)?,
            p_flags: read_u32_endian(buf, P64_FLAGS_OFF, is_le)?,
            p_offset: read_u64_endian(buf, P64_OFFSET_OFF, is_le)?,
            p_vaddr: read_u64_endian(buf, P64_VADDR_OFF, is_le)?,
            p_filesz: read_u64_endian(buf, P64_FILESZ_OFF, is_le)?,
            p_memsz: read_u64_endian(buf, P64_MEMSZ_OFF, is_le)?,
        })
    } else {
        Some(RawElfPhdr {
            p_type: read_u32_endian(buf, 0, is_le)?,
            p_offset: u64::from(read_u32_endian(buf, P32_OFFSET_OFF, is_le)?),
            p_vaddr: u64::from(read_u32_endian(buf, P32_VADDR_OFF, is_le)?),
            p_filesz: u64::from(read_u32_endian(buf, P32_FILESZ_OFF, is_le)?),
            p_memsz: u64::from(read_u32_endian(buf, P32_MEMSZ_OFF, is_le)?),
            p_flags: read_u32_endian(buf, P32_FLAGS_OFF, is_le)?,
        })
    }
}

fn populate_elf_phdrs_from_source(
    source: ByteSource<'_>,
    layout: ElfLayout,
    phdrs: &[RawElfPhdr],
    info: &mut ContainerInfo,
) {
    let mut has_relro = false;
    let mut dyn_range: Option<(u64, u64)> = None;
    for ph in phdrs {
        if ph.p_type == ELF_PT_GNU_STACK {
            info.nx = Some((ph.p_flags & elf_ph::PF_X) == 0);
        }
        if ph.p_type == ELF_PT_GNU_RELRO {
            has_relro = true;
        }
        if ph.p_type == elf_ph::PT_DYNAMIC && dyn_range.is_none() {
            dyn_range = Some((ph.p_offset, ph.p_filesz));
        }
        if ph.p_type == elf_ph::PT_INTERP && info.interpreter.is_none() {
            info.interpreter = read_elf_interp_from_source(source, ph.p_offset, ph.p_filesz);
        }
        if info.segments.len() < MAX_SEGMENTS {
            info.segments.push(SegmentEntry {
                kind: elf_pt_name(ph.p_type).to_string(),
                file_offset: format!("0x{:x}", ph.p_offset),
                file_offset_raw: ph.p_offset,
                file_size: ph.p_filesz,
                va: format!("0x{:x}", ph.p_vaddr),
                va_raw: ph.p_vaddr,
                vsize: ph.p_memsz,
                perms: elf_ph_perms(ph.p_flags),
            });
        } else {
            info.segments_truncated = true;
        }
    }
    info.relro = Some(classify_relro_from_source(source, layout, has_relro, dyn_range));
}

fn read_elf_interp_from_source(source: ByteSource<'_>, off: u64, size: u64) -> Option<String> {
    let want = usize::try_from(size).unwrap_or(MAX_INTERP_BYTES).min(MAX_INTERP_BYTES);
    if want == 0 {
        return None;
    }
    let buf = source.read_vec_at(off, want, MAX_INTERP_BYTES).ok()?;
    let trimmed = buf.split(|&b| b == 0).next()?;
    let s = std::str::from_utf8(trimmed).ok()?;
    (!s.is_empty()).then(|| sanitize_name(s))
}

fn classify_relro_from_source(
    source: ByteSource<'_>,
    layout: ElfLayout,
    has_relro: bool,
    dyn_range: Option<(u64, u64)>,
) -> &'static str {
    if !has_relro {
        return "none";
    }
    let Some((off, size)) = dyn_range else {
        return "partial";
    };
    let stride = if layout.is_64 { ELF64_DYN_SIZE } else { ELF32_DYN_SIZE };
    let want = usize::try_from(size).unwrap_or(MAX_DYNAMIC_BYTES).min(MAX_DYNAMIC_BYTES);
    let Ok(buf) = source.read_vec_at(off, want, MAX_DYNAMIC_BYTES) else {
        return "partial";
    };
    let mut idx = 0usize;
    while idx.saturating_add(stride) <= buf.len() {
        let (tag, val) = if layout.is_64 {
            (
                read_u64_endian(&buf, idx, layout.is_le).unwrap_or(0),
                read_u64_endian(&buf, idx + ELF32_DYN_SIZE, layout.is_le).unwrap_or(0),
            )
        } else {
            (
                u64::from(read_u32_endian(&buf, idx, layout.is_le).unwrap_or(0)),
                u64::from(read_u32_endian(&buf, idx + U32_LEN, layout.is_le).unwrap_or(0)),
            )
        };
        if tag == 0 {
            break;
        }
        let is_bind_now = tag == ELF_DYNAMIC_BIND_NOW
            || (tag == ELF_DYNAMIC_FLAGS && (val & ELF_DF_BIND_NOW) != 0)
            || (tag == ELF_DYNAMIC_FLAGS_1 && (val & ELF_DF_1_NOW) != 0);
        if is_bind_now {
            return "full";
        }
        idx = idx.saturating_add(stride);
    }
    "partial"
}

fn read_elf_shdrs(source: ByteSource<'_>, layout: ElfLayout) -> (Vec<RawElfShdr>, Option<String>) {
    if layout.shnum == 0 || layout.shoff == 0 {
        return (Vec::new(), None);
    }
    let Some(table_bytes) = layout.shnum.checked_mul(layout.shentsize) else {
        return (Vec::new(), Some("ELF section header table size overflow".to_string()));
    };
    let read_len = table_bytes.min(MAX_SHDR_TABLE_BYTES);
    let raw = match source.read_vec_at(layout.shoff, read_len, MAX_SHDR_TABLE_BYTES) {
        Ok(b) => b,
        Err(ByteSourceError::BudgetExceeded) => {
            return (Vec::new(), Some("Section header read exceeded byte-source budget".to_string()));
        }
        Err(_) => return (Vec::new(), Some("Section headers unreadable or truncated".to_string())),
    };
    let count = raw.len() / layout.shentsize;
    let mut shdrs = Vec::with_capacity(count);
    for idx in 0..count {
        let base = idx.saturating_mul(layout.shentsize);
        if let Some(sh) = decode_elf_shdr(&raw[base..base + layout.shentsize], layout.is_64, layout.is_le) {
            shdrs.push(sh);
        }
    }
    let warn = (count < layout.shnum).then(|| "ELF section header table partially truncated".to_string());
    (shdrs, warn)
}

fn decode_elf_shdr(buf: &[u8], is_64: bool, is_le: bool) -> Option<RawElfShdr> {
    const TYPE_OFF: usize = 4;
    const FLAGS_OFF: usize = 8;
    const S64_ADDR_OFF: usize = 16;
    const S64_OFFSET_OFF: usize = 24;
    const S64_SIZE_OFF: usize = 32;
    const S64_LINK_OFF: usize = 40;
    const S64_INFO_OFF: usize = 44;
    const S64_ENTSIZE_OFF: usize = 56;
    const S32_ADDR_OFF: usize = 12;
    const S32_OFFSET_OFF: usize = 16;
    const S32_SIZE_OFF: usize = 20;
    const S32_LINK_OFF: usize = 24;
    const S32_INFO_OFF: usize = 28;
    const S32_ENTSIZE_OFF: usize = 36;
    if is_64 {
        Some(RawElfShdr {
            sh_name: read_u32_endian(buf, 0, is_le)?,
            sh_type: read_u32_endian(buf, TYPE_OFF, is_le)?,
            sh_flags: read_u64_endian(buf, FLAGS_OFF, is_le)?,
            sh_addr: read_u64_endian(buf, S64_ADDR_OFF, is_le)?,
            sh_offset: read_u64_endian(buf, S64_OFFSET_OFF, is_le)?,
            sh_size: read_u64_endian(buf, S64_SIZE_OFF, is_le)?,
            sh_link: read_u32_endian(buf, S64_LINK_OFF, is_le)?,
            sh_info: read_u32_endian(buf, S64_INFO_OFF, is_le)?,
            sh_entsize: read_u64_endian(buf, S64_ENTSIZE_OFF, is_le)?,
        })
    } else {
        Some(RawElfShdr {
            sh_name: read_u32_endian(buf, 0, is_le)?,
            sh_type: read_u32_endian(buf, TYPE_OFF, is_le)?,
            sh_flags: u64::from(read_u32_endian(buf, FLAGS_OFF, is_le)?),
            sh_addr: u64::from(read_u32_endian(buf, S32_ADDR_OFF, is_le)?),
            sh_offset: u64::from(read_u32_endian(buf, S32_OFFSET_OFF, is_le)?),
            sh_size: u64::from(read_u32_endian(buf, S32_SIZE_OFF, is_le)?),
            sh_link: read_u32_endian(buf, S32_LINK_OFF, is_le)?,
            sh_info: read_u32_endian(buf, S32_INFO_OFF, is_le)?,
            sh_entsize: u64::from(read_u32_endian(buf, S32_ENTSIZE_OFF, is_le)?),
        })
    }
}

fn read_strtab_at(source: ByteSource<'_>, shdr: RawElfShdr) -> Vec<u8> {
    if shdr.sh_size == 0 || shdr.sh_type != elf_sh::SHT_STRTAB {
        return Vec::new();
    }
    let want = usize::try_from(shdr.sh_size).unwrap_or(MAX_STRTAB_BYTES).min(MAX_STRTAB_BYTES);
    source.read_vec_at(shdr.sh_offset, want, MAX_STRTAB_BYTES).unwrap_or_default()
}

pub(crate) fn read_cstr_from_table(table: &[u8], offset: usize) -> Option<&str> {
    let tail = table.get(offset..)?;
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    std::str::from_utf8(&tail[..end]).ok()
}

fn populate_elf_shdrs_from_source(
    source: ByteSource<'_>,
    layout: ElfLayout,
    shdrs: &[RawElfShdr],
    opts: ParseOptions,
    info: &mut ContainerInfo,
) {
    let shstrtab = if layout.shstrndx != 0 && layout.shstrndx < shdrs.len() {
        read_strtab_at(source, shdrs[layout.shstrndx])
    } else {
        Vec::new()
    };
    let mut has_symtab = false;
    let mut dynsym_shdr: Option<RawElfShdr> = None;
    let mut ent_budget = opts.max_entropy_bytes;
    let mut ent_count = 0usize;

    for (idx, sh) in shdrs.iter().enumerate() {
        if sh.sh_type == elf_sh::SHT_SYMTAB && sh.sh_size > 0 {
            has_symtab = true;
        }
        if sh.sh_type == elf_sh::SHT_DYNSYM && dynsym_shdr.is_none() {
            dynsym_shdr = Some(*sh);
        }
        if idx == 0 && sh.sh_type == elf_sh::SHT_NULL {
            continue;
        }
        if info.sections.len() >= MAX_SECTIONS {
            info.sections_truncated = true;
            continue;
        }
        let name = read_cstr_from_table(&shstrtab, sh.sh_name as usize)
            .filter(|s| !s.is_empty())
            .map(sanitize_name)
            .unwrap_or_else(|| format!("<sec_{}>", idx));
        let is_unbacked = sh.sh_type == elf_sh::SHT_NOBITS || sh.sh_size == 0;
        let file_size = if sh.sh_type == elf_sh::SHT_NOBITS { 0 } else { sh.sh_size };
        let entropy = if opts.compute_section_entropy && ent_count < opts.max_entropy_sections {
            let h = section_entropy_from_source(source, sh.sh_offset, file_size, is_unbacked, &mut ent_budget);
            if h.is_some() {
                ent_count = ent_count.saturating_add(1);
            }
            h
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
            perms: format_elf_section_perms(sh.sh_flags),
            entropy,
            is_unbacked,
            is_alloc: (sh.sh_flags & u64::from(elf_sh::SHF_ALLOC)) != 0,
        });
    }
    info.is_stripped = Some(!has_symtab);
    if opts.parse_symbols && let Some(ds) = dynsym_shdr {
        populate_elf_dynsym_from_source(source, layout, ds, shdrs, info);
    }
}

fn format_elf_section_perms(flags: u64) -> String {
    let mut s = String::with_capacity(PERMS_LEN);
    s.push(if (flags & u64::from(elf_sh::SHF_ALLOC)) != 0 { 'R' } else { '-' });
    s.push(if (flags & u64::from(elf_sh::SHF_WRITE)) != 0 { 'W' } else { '-' });
    s.push(if (flags & u64::from(elf_sh::SHF_EXECINSTR)) != 0 { 'X' } else { '-' });
    s
}

fn populate_elf_dynsym_from_source(
    source: ByteSource<'_>,
    layout: ElfLayout,
    ds: RawElfShdr,
    shdrs: &[RawElfShdr],
    info: &mut ContainerInfo,
) {
    let min_ent = if layout.is_64 { ELF64_SYM_MIN_SIZE } else { ELF32_SYM_MIN_SIZE };
    let entsize = usize::try_from(ds.sh_entsize).unwrap_or(0);
    if entsize < min_ent || (ds.sh_link as usize) >= shdrs.len() {
        return;
    }
    let dynstr = read_strtab_at(source, shdrs[ds.sh_link as usize]);
    if dynstr.is_empty() {
        return;
    }
    let want = usize::try_from(ds.sh_size).unwrap_or(MAX_DYNSYM_BYTES).min(MAX_DYNSYM_BYTES);
    let Ok(sym_raw) = source.read_vec_at(ds.sh_offset, want, MAX_DYNSYM_BYTES) else {
        return;
    };
    let count = sym_raw.len() / entsize;
    for idx in 1..count {
        let base = idx.saturating_mul(entsize);
        let Some((st_name, st_info, st_shndx, st_value)) =
            decode_elf_sym(&sym_raw[base..base + entsize], layout.is_64, layout.is_le)
        else {
            continue;
        };
        let bind = st_info >> ELF_BIND_SHIFT;
        if bind != ELF_STB_GLOBAL && bind != ELF_STB_WEAK {
            continue;
        }
        let Some(name) = read_cstr_from_table(&dynstr, st_name as usize).filter(|s| !s.is_empty())
        else {
            continue;
        };
        if st_shndx == ELF_SHN_UNDEF && st_value == 0 {
            push_capped_symbol(&mut info.imports, &mut info.imports_truncated, name);
        } else if st_shndx != ELF_SHN_UNDEF {
            push_capped_symbol(&mut info.exports, &mut info.exports_truncated, name);
        }
    }
}

fn decode_elf_sym(buf: &[u8], is_64: bool, is_le: bool) -> Option<(u32, u8, u16, u64)> {
    const S64_INFO_OFF: usize = 4;
    const S64_SHNDX_OFF: usize = 6;
    const S64_VAL_OFF: usize = 8;
    const S32_VAL_OFF: usize = 4;
    const S32_INFO_OFF: usize = 12;
    const S32_SHNDX_OFF: usize = 14;
    if is_64 {
        Some((
            read_u32_endian(buf, 0, is_le)?,
            *buf.get(S64_INFO_OFF)?,
            read_u16_endian(buf, S64_SHNDX_OFF, is_le)?,
            read_u64_endian(buf, S64_VAL_OFF, is_le)?,
        ))
    } else {
        Some((
            read_u32_endian(buf, 0, is_le)?,
            *buf.get(S32_INFO_OFF)?,
            read_u16_endian(buf, S32_SHNDX_OFF, is_le)?,
            u64::from(read_u32_endian(buf, S32_VAL_OFF, is_le)?),
        ))
    }
}

pub(crate) fn push_capped_symbol(dst: &mut Vec<String>, truncated: &mut bool, raw: &str) {
    if dst.len() < MAX_SYMBOLS {
        dst.push(sanitize_name(raw));
    } else {
        *truncated = true;
    }
}

fn parse_ar_from_source(source: ByteSource<'_>) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Archive;
    info.file_type = Some("Unix Archive (.a)".to_string());
    let mut off = AR_MAGIC_LEN as u64;
    let total = source.total_len();
    let mut hdr = [0u8; AR_HDR_LEN];
    let mut visited = 0usize;

    while visited < MAX_AR_HEADERS_VISITED && off.saturating_add(AR_HDR_LEN as u64) <= total {
        visited = visited.saturating_add(1);
        if source.read_exact_at(off, &mut hdr).is_err() {
            break;
        }
        if &hdr[AR_FMAG_OFF..AR_HDR_LEN] != b"`\n" {
            break;
        }
        let raw_name = String::from_utf8_lossy(&hdr[..AR_NAME_LEN]);
        let name = raw_name.trim_end_matches([' ', '/']);
        let size_str = String::from_utf8_lossy(&hdr[AR_SIZE_OFF..AR_SIZE_END]);
        let Ok(member_size) = size_str.trim().parse::<u64>() else {
            break;
        };
        if !name.is_empty() && name != "/" && name != "//" {
            if info.archive_members.len() < MAX_ARCHIVE_MEMBERS {
                info.archive_members.push(sanitize_name(name));
            } else {
                info.parse_warning = Some(format!(
                    "Archive member list capped at {}",
                    MAX_ARCHIVE_MEMBERS
                ));
                break;
            }
        }
        let padded = member_size.saturating_add(member_size & 1);
        let Some(next_off) = off.checked_add(AR_HDR_LEN as u64).and_then(|o| o.checked_add(padded))
        else {
            break;
        };
        if next_off <= off {
            break;
        }
        off = next_off;
    }
    info
}
