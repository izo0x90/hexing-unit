//! Bounded, zero-copy Mach-O thin 32/64 (LE/BE) and Universal Fat Mach-O 32/64 header sniffer.

use crate::arch::ArchKind;
use crate::container::{
    BITS_32, BITS_64, CodeRegion, DetectedContainer, MAX_CODE_REGIONS, MAX_VA_MAPPINGS, U32_BYTES,
    U64_BYTES, push_warning, read_cstr_bounded, read_u32, read_u64,
};

const MAX_MACHO_CMDS: usize = 512;
pub(crate) const MAX_FAT_ARCHS: usize = 32;
const MAX_FAT_ALIGN_POW2: u32 = 31;

pub(crate) const MH_MAGIC: u32 = 0xFEED_FACE;
pub(crate) const MH_CIGAM: u32 = 0xCEFA_EDFE;
pub(crate) const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub(crate) const MH_CIGAM_64: u32 = 0xCFFA_EDFE;
pub(crate) const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub(crate) const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
pub(crate) const FAT_NFAT_OFF: usize = 4;
const FAT_HEADER_SIZE: usize = 8;
const FAT_ARCH32_SIZE: usize = 20;
const FAT_ARCH64_SIZE: usize = 32;
const FAT_ARCH_OFFSET_OFF: usize = 8;
const FAT_ARCH32_SIZE_OFF: usize = 12;
const FAT_ARCH32_ALIGN_OFF: usize = 16;
const FAT_ARCH64_SIZE_OFF: usize = 16;
const FAT_ARCH64_ALIGN_OFF: usize = 24;
pub(crate) const MACHO_HDR32_SIZE: usize = 28;
pub(crate) const MACHO_HDR64_SIZE: usize = 32;
const MACHO_CPUTYPE_OFF: usize = 4;
const MACHO_NCMDS_OFF: usize = 16;
pub(crate) const MACHO_SIZEOFCMDS_OFF: usize = 20;
const MACHO_CMD_MIN_SIZE: usize = 8;
const MACHO_CMDSIZE_OFF: usize = 4;
const MACHO_LC_MAIN_MIN_SIZE: usize = 16;
const MACHO_LC_MAIN_ENTRY_OFF: usize = 8;
const MACHO_SEG_NAME_OFF: usize = 8;
const MACHO_SEG_NAME_LEN: usize = 16;
const MACHO_SEG32_MIN_SIZE: usize = 56;
const MACHO_SEG32_VMADDR_OFF: usize = 24;
const MACHO_SEG32_FILEOFF_OFF: usize = 32;
const MACHO_SEG32_FILESZ_OFF: usize = 36;
const MACHO_SEG32_INITPROT_OFF: usize = 44;
const MACHO_SEG64_MIN_SIZE: usize = 72;
const MACHO_SEG64_VMADDR_OFF: usize = 24;
const MACHO_SEG64_FILEOFF_OFF: usize = 40;
const MACHO_SEG64_FILESZ_OFF: usize = 48;
const MACHO_SEG64_INITPROT_OFF: usize = 60;
const MACHO_THREAD_TUPLE_HDR: usize = 8;
const MACHO_X86_THREAD_STATE32: u32 = 1;
const MACHO_X86_THREAD_STATE64: u32 = 4;
const MACHO_X86_THREAD_STATE_UNIV: u32 = 6;
const MACHO_ARM_THREAD_STATE32: u32 = 1;
const MACHO_ARM_THREAD_STATE64: u32 = 6;
const MACHO_X86_64_RIP_OFF: usize = 16 * 8;
const MACHO_X86_EIP_OFF: usize = 10 * 4;
const MACHO_ARM64_PC_OFF: usize = 32 * 8;
const MACHO_ARM32_PC_OFF: usize = 15 * 4;
const LC_SEGMENT: u32 = 0x01;
const LC_UNIXTHREAD: u32 = 0x05;
const LC_SEGMENT_64: u32 = 0x19;
const LC_MAIN: u32 = 0x8000_0028;
const VM_PROT_EXECUTE: u32 = 0x04;
const CPU_TYPE_X86: u32 = 7;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM: u32 = 12;
const CPU_TYPE_ARM64: u32 = 0x0100_000C;

pub(crate) fn is_thin_macho_magic(magic_be: u32) -> bool {
    matches!(magic_be, MH_MAGIC | MH_CIGAM | MH_MAGIC_64 | MH_CIGAM_64)
}

pub(crate) fn is_known_macho_cpu(cputype: u32) -> bool {
    matches!(cputype, CPU_TYPE_X86 | CPU_TYPE_X86_64 | CPU_TYPE_ARM | CPU_TYPE_ARM64)
}

pub(crate) fn try_parse_macho_or_fat(bytes: &[u8]) -> Option<DetectedContainer> {
    let magic_be = read_u32(bytes, 0, false)?;
    if magic_be == FAT_MAGIC || magic_be == FAT_MAGIC_64 {
        return try_parse_fat_macho(bytes, magic_be == FAT_MAGIC_64);
    }
    if is_thin_macho_magic(magic_be) {
        return parse_thin_macho(bytes, 0, None);
    }
    None
}

pub(crate) struct FatArchEntry {
    pub(crate) cputype: u32,
    pub(crate) offset: u64,
    pub(crate) size: u64,
}

pub(crate) fn read_fat_arch_table(
    bytes: &[u8],
    nfat: usize,
    is_fat64: bool,
) -> Option<Vec<FatArchEntry>> {
    let entry_size = if is_fat64 { FAT_ARCH64_SIZE } else { FAT_ARCH32_SIZE };
    let header_end = FAT_HEADER_SIZE.checked_add(nfat.checked_mul(entry_size)?)?;
    if header_end > bytes.len() {
        return None;
    }
    let mut slices = Vec::with_capacity(nfat);
    for i in 0..nfat {
        let off = FAT_HEADER_SIZE + i * entry_size;
        let cputype = read_u32(bytes, off, false)?;
        let (slice_off, slice_size, align) = if is_fat64 {
            (
                read_u64(bytes, off + FAT_ARCH_OFFSET_OFF, false)?,
                read_u64(bytes, off + FAT_ARCH64_SIZE_OFF, false)?,
                read_u32(bytes, off + FAT_ARCH64_ALIGN_OFF, false)?,
            )
        } else {
            (
                u64::from(read_u32(bytes, off + FAT_ARCH_OFFSET_OFF, false)?),
                u64::from(read_u32(bytes, off + FAT_ARCH32_SIZE_OFF, false)?),
                read_u32(bytes, off + FAT_ARCH32_ALIGN_OFF, false)?,
            )
        };
        if slice_off < header_end as u64
            || slice_size < MACHO_HDR32_SIZE as u64
            || align > MAX_FAT_ALIGN_POW2
            || slice_off.checked_add(slice_size).is_none()
        {
            return None;
        }
        slices.push(FatArchEntry {
            cputype,
            offset: slice_off,
            size: slice_size,
        });
    }
    Some(slices)
}

fn try_parse_fat_macho(bytes: &[u8], is_fat64: bool) -> Option<DetectedContainer> {
    let nfat = read_u32(bytes, FAT_NFAT_OFF, false)? as usize;
    if nfat == 0 || nfat > MAX_FAT_ARCHS {
        return None;
    }
    let slices = read_fat_arch_table(bytes, nfat, is_fat64)?;
    let fmt = format!("Mach-O Fat ({} slices)", nfat);
    let mut saw_in_window_magic = false;
    for entry in &slices {
        if let Ok(off_us) = usize::try_from(entry.offset)
            && let Some(m) = read_u32(bytes, off_us, false)
        {
            if !is_thin_macho_magic(m) {
                return None;
            }
            saw_in_window_magic = true;
            let end_us = usize::try_from(entry.size)
                .ok()
                .and_then(|sz| off_us.checked_add(sz))
                .unwrap_or(bytes.len())
                .min(bytes.len());
            if let Some(det) = parse_thin_macho(&bytes[off_us..end_us], entry.offset, Some(fmt.clone()))
            {
                return Some(det);
            }
        }
    }
    if !saw_in_window_magic && !is_known_macho_cpu(slices[0].cputype) {
        return None;
    }
    let mut warn =
        Some("Fat Mach-O slice headers lie beyond file_head window; pass explicit offset".to_string());
    let arch = map_macho_cpu(slices[0].cputype, &mut warn);
    Some(DetectedContainer {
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
    })
}

pub(crate) fn map_macho_cpu(cputype: u32, warning: &mut Option<String>) -> ArchKind {
    match cputype {
        CPU_TYPE_X86_64 => ArchKind::X86_64,
        CPU_TYPE_X86 => ArchKind::X86,
        CPU_TYPE_ARM64 => ArchKind::Arm64,
        CPU_TYPE_ARM => ArchKind::Arm,
        other => {
            push_warning(warning, &format!("unmapped Mach-O cputype 0x{:x}; defaulted to x86_64", other));
            ArchKind::X86_64
        }
    }
}

struct MachoSeg {
    name: String,
    vmaddr: u64,
    fileoff: u64,
    filesize: u64,
    exec: bool,
}

pub(crate) fn parse_thin_macho(
    bytes: &[u8],
    fat_offset: u64,
    format_override: Option<String>,
) -> Option<DetectedContainer> {
    let magic_be = read_u32(bytes, 0, false)?;
    let (is_64, le) = match magic_be {
        MH_MAGIC => (false, false),
        MH_CIGAM => (false, true),
        MH_MAGIC_64 => (true, false),
        MH_CIGAM_64 => (true, true),
        _ => return None,
    };
    let hdr_size = if is_64 { MACHO_HDR64_SIZE } else { MACHO_HDR32_SIZE };
    if bytes.len() < hdr_size {
        return None;
    }
    let cputype = read_u32(bytes, MACHO_CPUTYPE_OFF, le)?;
    let ncmds = read_u32(bytes, MACHO_NCMDS_OFF, le)? as usize;
    let sizeofcmds = read_u32(bytes, MACHO_SIZEOFCMDS_OFF, le)? as usize;
    let mut warning = None;
    if ncmds > MAX_MACHO_CMDS {
        push_warning(&mut warning, "Mach-O load commands capped at 512");
    }
    let arch = map_macho_cpu(cputype, &mut warning);

    let cmds_end = hdr_size.saturating_add(sizeofcmds).min(bytes.len());
    let (segs, lc_main_off, unixthread_va) =
        parse_macho_load_cmds(bytes, hdr_size, cmds_end, ncmds, le, arch, &mut warning);
    let (regions, va_mappings, entry_va, entry_file_off) =
        finalize_macho_regions(&segs, fat_offset, lc_main_off, unixthread_va);

    let format = format_override
        .unwrap_or_else(|| if is_64 { "Mach-O 64" } else { "Mach-O 32" }.to_string());
    Some(DetectedContainer {
        format,
        arch,
        arch_source: "container_header",
        bits: if is_64 { BITS_64 } else { BITS_32 },
        endian: if le { "little" } else { "big" },
        entry_va,
        entry_file_offset: entry_file_off,
        thumb_entry: false,
        code_regions: regions,
        va_mappings,
        warning,
    })
}

fn parse_macho_load_cmds(
    bytes: &[u8],
    start: usize,
    cmds_end: usize,
    ncmds: usize,
    le: bool,
    arch: ArchKind,
    warning: &mut Option<String>,
) -> (Vec<MachoSeg>, Option<u64>, Option<u64>) {
    let mut segs = Vec::new();
    let mut lc_main_off = None;
    let mut unixthread_va = None;
    let mut cursor = start;
    let count = ncmds.min(MAX_MACHO_CMDS);
    for _ in 0..count {
        if cursor.saturating_add(MACHO_CMD_MIN_SIZE) > cmds_end {
            break;
        }
        let Some(cmd) = read_u32(bytes, cursor, le) else {
            break;
        };
        let Some(cmdsize) = read_u32(bytes, cursor + MACHO_CMDSIZE_OFF, le).map(|v| v as usize) else {
            break;
        };
        if cmdsize < MACHO_CMD_MIN_SIZE || cursor.checked_add(cmdsize).is_none_or(|e| e > cmds_end) {
            push_warning(warning, "invalid Mach-O load command size; stopped parsing commands");
            break;
        }
        match cmd {
            LC_SEGMENT => {
                if let Some(seg) = parse_macho_seg32(bytes, cursor, cmdsize, le) {
                    segs.push(seg);
                }
            }
            LC_SEGMENT_64 => {
                if let Some(seg) = parse_macho_seg64(bytes, cursor, cmdsize, le) {
                    segs.push(seg);
                }
            }
            LC_MAIN if cmdsize >= MACHO_LC_MAIN_MIN_SIZE => {
                lc_main_off = read_u64(bytes, cursor + MACHO_LC_MAIN_ENTRY_OFF, le);
            }
            LC_UNIXTHREAD if unixthread_va.is_none() => {
                unixthread_va = parse_macho_unixthread_pc(bytes, cursor, cmdsize, le, arch);
            }
            _ => {}
        }
        cursor += cmdsize;
    }
    (segs, lc_main_off, unixthread_va)
}

fn parse_macho_seg32(bytes: &[u8], off: usize, cmdsize: usize, le: bool) -> Option<MachoSeg> {
    if cmdsize < MACHO_SEG32_MIN_SIZE {
        return None;
    }
    let name = read_cstr_bounded(bytes, off + MACHO_SEG_NAME_OFF, MACHO_SEG_NAME_LEN);
    let vmaddr = u64::from(read_u32(bytes, off + MACHO_SEG32_VMADDR_OFF, le)?);
    let fileoff = u64::from(read_u32(bytes, off + MACHO_SEG32_FILEOFF_OFF, le)?);
    let filesize = u64::from(read_u32(bytes, off + MACHO_SEG32_FILESZ_OFF, le)?);
    let initprot = read_u32(bytes, off + MACHO_SEG32_INITPROT_OFF, le)?;
    Some(MachoSeg {
        name,
        vmaddr,
        fileoff,
        filesize,
        exec: (initprot & VM_PROT_EXECUTE) != 0,
    })
}

fn parse_macho_seg64(bytes: &[u8], off: usize, cmdsize: usize, le: bool) -> Option<MachoSeg> {
    if cmdsize < MACHO_SEG64_MIN_SIZE {
        return None;
    }
    let name = read_cstr_bounded(bytes, off + MACHO_SEG_NAME_OFF, MACHO_SEG_NAME_LEN);
    let vmaddr = read_u64(bytes, off + MACHO_SEG64_VMADDR_OFF, le)?;
    let fileoff = read_u64(bytes, off + MACHO_SEG64_FILEOFF_OFF, le)?;
    let filesize = read_u64(bytes, off + MACHO_SEG64_FILESZ_OFF, le)?;
    let initprot = read_u32(bytes, off + MACHO_SEG64_INITPROT_OFF, le)?;
    Some(MachoSeg {
        name,
        vmaddr,
        fileoff,
        filesize,
        exec: (initprot & VM_PROT_EXECUTE) != 0,
    })
}

fn extract_thread_state_pc(
    bytes: &[u8],
    flavor: u32,
    state_off: usize,
    state_end: usize,
    le: bool,
    arch: ArchKind,
) -> Option<u64> {
    match (arch, flavor) {
        (ArchKind::X86_64, MACHO_X86_THREAD_STATE64) => {
            let pc_off = state_off.checked_add(MACHO_X86_64_RIP_OFF)?;
            (pc_off.checked_add(U64_BYTES)? <= state_end).then(|| read_u64(bytes, pc_off, le))?
        }
        (ArchKind::X86, MACHO_X86_THREAD_STATE32) => {
            let pc_off = state_off.checked_add(MACHO_X86_EIP_OFF)?;
            (pc_off.checked_add(U32_BYTES)? <= state_end)
                .then(|| read_u32(bytes, pc_off, le).map(u64::from))?
        }
        (ArchKind::X86_64 | ArchKind::X86, MACHO_X86_THREAD_STATE_UNIV) => {
            if state_off.checked_add(MACHO_THREAD_TUPLE_HDR)? > state_end {
                return None;
            }
            let inner_flavor = read_u32(bytes, state_off, le)?;
            extract_thread_state_pc(
                bytes,
                inner_flavor,
                state_off.checked_add(MACHO_THREAD_TUPLE_HDR)?,
                state_end,
                le,
                arch,
            )
        }
        (ArchKind::Arm64, MACHO_ARM_THREAD_STATE64) => {
            let pc_off = state_off.checked_add(MACHO_ARM64_PC_OFF)?;
            (pc_off.checked_add(U64_BYTES)? <= state_end).then(|| read_u64(bytes, pc_off, le))?
        }
        (ArchKind::Arm | ArchKind::Thumb, MACHO_ARM_THREAD_STATE32) => {
            let pc_off = state_off.checked_add(MACHO_ARM32_PC_OFF)?;
            (pc_off.checked_add(U32_BYTES)? <= state_end)
                .then(|| read_u32(bytes, pc_off, le).map(u64::from))?
        }
        _ => None,
    }
}

fn parse_macho_unixthread_pc(
    bytes: &[u8],
    off: usize,
    cmdsize: usize,
    le: bool,
    arch: ArchKind,
) -> Option<u64> {
    let cmd_end = off.checked_add(cmdsize)?;
    let mut cur = off.checked_add(MACHO_CMD_MIN_SIZE)?;
    while cur.checked_add(MACHO_THREAD_TUPLE_HDR).is_some_and(|e| e <= cmd_end) {
        let flavor = read_u32(bytes, cur, le)?;
        let count_words = read_u32(bytes, cur + U32_BYTES, le)? as usize;
        let state_off = cur.checked_add(MACHO_THREAD_TUPLE_HDR)?;
        let state_bytes = count_words.checked_mul(U32_BYTES)?;
        let state_end = state_off.checked_add(state_bytes)?;
        if state_end > cmd_end {
            break;
        }
        if let Some(pc) = extract_thread_state_pc(bytes, flavor, state_off, state_end, le, arch) {
            return Some(pc);
        }
        cur = state_end;
    }
    None
}

fn finalize_macho_regions(
    segs: &[MachoSeg],
    fat_offset: u64,
    lc_main_off: Option<u64>,
    unixthread_va: Option<u64>,
) -> (Vec<CodeRegion>, Vec<CodeRegion>, Option<u64>, Option<u64>) {
    let mut regions = Vec::new();
    let mut va_mappings = Vec::new();
    for seg in segs {
        if seg.filesize > 0 && let Some(abs_off) = fat_offset.checked_add(seg.fileoff) {
            let reg = CodeRegion {
                name: if seg.name.is_empty() { "__TEXT".to_string() } else { seg.name.clone() },
                file_offset: abs_off,
                va: seg.vmaddr,
                size: seg.filesize,
            };
            if seg.exec && regions.len() < MAX_CODE_REGIONS {
                regions.push(reg);
            } else if va_mappings.len() < MAX_VA_MAPPINGS {
                va_mappings.push(reg);
            }
        }
    }
    if let Some(entryoff) = lc_main_off {
        let entry_file_off = fat_offset.checked_add(entryoff);
        let entry_va = segs.iter().find_map(|s| {
            let end = s.fileoff.saturating_add(s.filesize);
            if entryoff >= s.fileoff && entryoff < end {
                s.vmaddr.checked_add(entryoff - s.fileoff)
            } else {
                None
            }
        });
        return (regions, va_mappings, entry_va, entry_file_off);
    }
    if let Some(va) = unixthread_va {
        let entry_file_off = segs.iter().find_map(|s| {
            let end = s.vmaddr.saturating_add(s.filesize);
            if va >= s.vmaddr && va < end {
                fat_offset.checked_add(s.fileoff.checked_add(va - s.vmaddr)?)
            } else {
                None
            }
        });
        return (regions, va_mappings, Some(va), entry_file_off);
    }
    (regions, va_mappings, None, None)
}
