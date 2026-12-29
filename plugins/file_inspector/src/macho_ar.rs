//! Bounded Mach-O (thin + Universal/Fat with truncated fallback) and Unix `ar` archive parsers.

use goblin::mach::constants::cputype;
use goblin::mach::header as mach_hdr;
use goblin::mach::load_command::{CommandVariant, LoadCommand};
use goblin::mach::{Mach, MachO, MultiArch};

use crate::container::{
    BIT_WIDTH_32, BIT_WIDTH_64, ContainerInfo, ContainerKind, MAX_ARCHIVE_MEMBERS, MAX_SECTIONS,
    MAX_SEGMENTS, MAX_SYMBOLS, PERMS_LEN, ParseOptions, SectionEntry, SegmentEntry, U32_LEN,
    U64_LEN, read_u32_endian, read_u64_endian, sanitize_name, section_entropy_budgeted,
};

const MAX_MACHO_CMDS: u32 = 4096;
const MAX_FAT_ARCHS: usize = 32;
const MACHO_MIN_HDR32_LEN: usize = 28;
const MACHO_MIN_HDR64_LEN: usize = 32;
const MACHO_CPUTYPE_OFF: usize = 4;
const MACHO_FILETYPE_OFF: usize = 12;
const MACHO_NCMDS_OFF: usize = 16;
const MACHO_FLAGS_OFF: usize = 24;
const MACHO_S_ZEROFILL: u32 = 0x1;
const MACHO_S_GB_ZEROFILL: u32 = 0x0C;
const MACHO_S_THREAD_LOCAL_ZEROFILL: u32 = 0x12;
const MACHO_SECTION_TYPE_MASK: u32 = 0xFF;
const MACHO_VM_PROT_READ: u32 = 0x1;
const MACHO_VM_PROT_WRITE: u32 = 0x2;
const MACHO_VM_PROT_EXEC: u32 = 0x4;
const MACHO_MH_PIE: u32 = 0x0020_0000;
const MACHO_LC_SEGMENT: u32 = 0x1;
const MACHO_LC_SEGMENT_64: u32 = 0x19;
const MACHO_LC_HDR_LEN: usize = 8;
const MACHO_SEG_NAME_OFF: usize = 8;
const MACHO_SEG_NAME_LEN: usize = 16;
const MACHO_SEG32_MIN_LEN: usize = 56;
const MACHO_SEG64_MIN_LEN: usize = 72;
const MACHO_SEG32_VMADDR_OFF: usize = 24;
const MACHO_SEG32_VMSIZE_OFF: usize = 28;
const MACHO_SEG32_FILEOFF_OFF: usize = 32;
const MACHO_SEG32_FILESIZE_OFF: usize = 36;
const MACHO_SEG32_INITPROT_OFF: usize = 44;
const MACHO_SEG64_VMADDR_OFF: usize = 24;
const MACHO_SEG64_VMSIZE_OFF: usize = 32;
const MACHO_SEG64_FILEOFF_OFF: usize = 40;
const MACHO_SEG64_FILESIZE_OFF: usize = 48;
const MACHO_SEG64_INITPROT_OFF: usize = 60;

const MACHO_MAGIC_32_BE: u32 = 0xFEED_FACE;
const MACHO_MAGIC_32_LE: u32 = 0xCEFA_EDFE;
const MACHO_MAGIC_64_BE: u32 = 0xFEED_FACF;
const MACHO_MAGIC_64_LE: u32 = 0xCFFA_EDFE;
const MACHO_MAGIC_FAT_32: u32 = 0xCAFE_BABE;
const MACHO_MAGIC_FAT_64: u32 = 0xCAFE_BABF;

const AR_MAGIC_LEN: usize = 8;
const AR_HDR_LEN: usize = 60;
const AR_NAME_LEN: usize = 16;
const AR_SIZE_OFF: usize = 48;
const AR_SIZE_END: usize = 58;
const AR_FMAG_OFF: usize = 58;

pub fn is_macho_magic(bytes: &[u8]) -> bool {
    let Some(magic) = read_u32_endian(bytes, 0, false) else {
        return false;
    };
    if matches!(
        magic,
        MACHO_MAGIC_32_BE | MACHO_MAGIC_32_LE | MACHO_MAGIC_64_BE | MACHO_MAGIC_64_LE
    ) {
        return true;
    }
    if matches!(magic, MACHO_MAGIC_FAT_32 | MACHO_MAGIC_FAT_64)
        && let Some(nfat) = read_u32_endian(bytes, U32_LEN, false)
    {
        return (1..=MAX_FAT_ARCHS as u32).contains(&nfat);
    }
    false
}

pub fn parse_macho_phased(bytes: &[u8], opts: ParseOptions, budget: &mut usize) -> ContainerInfo {
    if let Err(msg) = validate_macho_caps(bytes) {
        let mut info = ContainerInfo::none();
        info.kind = ContainerKind::MachO;
        info.parse_warning = Some(msg);
        return info;
    }
    match Mach::parse(bytes) {
        Ok(Mach::Binary(macho)) => build_macho_single(bytes, &macho, 0, opts, budget),
        Ok(Mach::Fat(fat)) => build_macho_fat(bytes, &fat, opts, budget),
        Err(_) => parse_macho_truncated_fallback(bytes, 0),
    }
}

fn validate_macho_caps(bytes: &[u8]) -> Result<(), String> {
    let Some(magic_be) = read_u32_endian(bytes, 0, false) else {
        return Err("Mach-O header truncated".to_string());
    };
    if matches!(magic_be, MACHO_MAGIC_FAT_32 | MACHO_MAGIC_FAT_64) {
        let Some(nfat) = read_u32_endian(bytes, U32_LEN, false) else {
            return Err("Universal Mach-O header truncated".to_string());
        };
        if nfat == 0 || nfat > MAX_FAT_ARCHS as u32 {
            return Err(format!(
                "Universal Mach-O nfat_arch ({}) exceeds safety cap {}",
                nfat, MAX_FAT_ARCHS
            ));
        }
        return Ok(());
    }
    let is_le = matches!(magic_be, MACHO_MAGIC_32_LE | MACHO_MAGIC_64_LE);
    let is_64 = matches!(magic_be, MACHO_MAGIC_64_BE | MACHO_MAGIC_64_LE);
    let min_len = if is_64 {
        MACHO_MIN_HDR64_LEN
    } else {
        MACHO_MIN_HDR32_LEN
    };
    if bytes.len() < min_len {
        return Err("Mach-O header truncated".to_string());
    }
    let ncmds = read_u32_endian(bytes, MACHO_NCMDS_OFF, is_le).unwrap_or(0);
    if ncmds > MAX_MACHO_CMDS {
        return Err(format!(
            "Mach-O ncmds ({}) exceeds safety cap {}",
            ncmds, MAX_MACHO_CMDS
        ));
    }
    Ok(())
}

fn build_macho_fat(
    bytes: &[u8],
    fat: &MultiArch<'_>,
    opts: ParseOptions,
    budget: &mut usize,
) -> ContainerInfo {
    let mut arches = Vec::new();
    let mut first_bin: Option<ContainerInfo> = None;
    for (idx, arch_res) in fat.iter_arches().enumerate() {
        if idx >= MAX_FAT_ARCHS {
            break;
        }
        let Ok(arch) = arch_res else {
            continue;
        };
        arches.push(macho_cpu_name(arch.cputype()).to_string());
        if first_bin.is_none() {
            first_bin = parse_fat_first_arch(
                bytes,
                u64::from(arch.offset),
                u64::from(arch.size),
                opts,
                budget,
            );
        }
    }
    let mut info = first_bin.unwrap_or_else(|| {
        let mut c = ContainerInfo::none();
        c.kind = ContainerKind::MachO;
        c
    });
    info.file_type = Some(format!("Mach-O Universal [{}]", arches.join(", ")));
    if info.segments.is_empty() && info.parse_warning.is_none() {
        info.parse_warning = Some(
            "Universal Mach-O arch slice lies beyond inspected prefix; listed architectures only"
                .to_string(),
        );
    }
    info
}

fn parse_fat_first_arch(
    bytes: &[u8],
    arch_offset: u64,
    arch_size: u64,
    opts: ParseOptions,
    budget: &mut usize,
) -> Option<ContainerInfo> {
    let start = usize::try_from(arch_offset).ok()?;
    if start >= bytes.len() {
        return None;
    }
    let end = usize::try_from(arch_size)
        .ok()
        .and_then(|sz| start.checked_add(sz))
        .unwrap_or(bytes.len())
        .min(bytes.len());
    let slice = bytes.get(start..end)?;
    if let Err(msg) = validate_macho_caps(slice) {
        let mut warn_info = ContainerInfo::none();
        warn_info.kind = ContainerKind::MachO;
        warn_info.parse_warning = Some(msg);
        return Some(warn_info);
    }
    if let Ok(m) = MachO::parse(slice, 0) {
        return Some(build_macho_single(slice, &m, arch_offset, opts, budget));
    }
    Some(parse_macho_truncated_fallback(slice, arch_offset))
}

fn build_macho_single(
    slice: &[u8],
    macho: &MachO<'_>,
    arch_file_offset: u64,
    opts: ParseOptions,
    budget: &mut usize,
) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::MachO;
    info.arch = Some(macho_cpu_name(macho.header.cputype()).to_string());
    info.bits = Some(if macho.is_64 {
        BIT_WIDTH_64
    } else {
        BIT_WIDTH_32
    });
    info.endian = Some(if macho.little_endian { "little" } else { "big" });
    info.file_type = Some(macho_filetype_name(macho.header.filetype).to_string());
    if macho.entry != 0 {
        info.entry_point = Some(format!("0x{:x}", macho.entry));
    }
    let is_pie = (macho.header.flags & MACHO_MH_PIE) != 0;
    info.is_pie = Some(is_pie);
    info.aslr = Some(is_pie);
    info.interpreter = macho_dylinker(&macho.load_commands);
    populate_macho_segments_and_sections(slice, macho, arch_file_offset, opts, budget, &mut info);
    if opts.parse_symbols {
        populate_macho_symbols(macho, &mut info);
    }
    info
}

fn parse_macho_truncated_fallback(slice: &[u8], arch_file_offset: u64) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::MachO;
    let Some(magic_be) = read_u32_endian(slice, 0, false) else {
        info.parse_warning = Some("Mach-O header truncated".to_string());
        return info;
    };
    let is_le = matches!(magic_be, MACHO_MAGIC_32_LE | MACHO_MAGIC_64_LE);
    let is_64 = matches!(magic_be, MACHO_MAGIC_64_BE | MACHO_MAGIC_64_LE);
    let hdr_len = if is_64 {
        MACHO_MIN_HDR64_LEN
    } else {
        MACHO_MIN_HDR32_LEN
    };
    if slice.len() < hdr_len {
        info.parse_warning = Some("Mach-O header truncated".to_string());
        return info;
    }
    let cpu = read_u32_endian(slice, MACHO_CPUTYPE_OFF, is_le).unwrap_or(0);
    let ft = read_u32_endian(slice, MACHO_FILETYPE_OFF, is_le).unwrap_or(0);
    let ncmds = read_u32_endian(slice, MACHO_NCMDS_OFF, is_le)
        .unwrap_or(0)
        .min(MAX_MACHO_CMDS);
    let flags = read_u32_endian(slice, MACHO_FLAGS_OFF, is_le).unwrap_or(0);
    info.arch = Some(macho_cpu_name(cpu).to_string());
    info.bits = Some(if is_64 { BIT_WIDTH_64 } else { BIT_WIDTH_32 });
    info.endian = Some(if is_le { "little" } else { "big" });
    info.file_type = Some(macho_filetype_name(ft).to_string());
    let is_pie = (flags & MACHO_MH_PIE) != 0;
    info.is_pie = Some(is_pie);
    info.aslr = Some(is_pie);
    scan_macho_segment_commands(slice, hdr_len, ncmds, is_le, arch_file_offset, &mut info);
    info.parse_warning = Some(
        "Mach-O body truncated beyond inspected slice; header + segment commands parsed"
            .to_string(),
    );
    info
}

fn scan_macho_segment_commands(
    slice: &[u8],
    mut off: usize,
    ncmds: u32,
    is_le: bool,
    arch_file_offset: u64,
    info: &mut ContainerInfo,
) {
    for _ in 0..ncmds {
        let Some(cmd) = read_u32_endian(slice, off, is_le) else {
            break;
        };
        let Some(cmdsize) = read_u32_endian(slice, off.saturating_add(U32_LEN), is_le) else {
            break;
        };
        let size = cmdsize as usize;
        if size < MACHO_LC_HDR_LEN {
            break;
        }
        let Some(end) = off.checked_add(size) else {
            break;
        };
        let Some(lc_bytes) = slice.get(off..end) else {
            break;
        };
        if let Some(seg) = decode_macho_seg_cmd(cmd, lc_bytes, is_le, arch_file_offset) {
            if info.segments.len() >= MAX_SEGMENTS {
                info.segments_truncated = true;
                break;
            }
            if seg.kind == "__TEXT" && info.image_base.is_none() {
                info.image_base = Some(seg.va_raw);
            }
            info.segments.push(seg);
        }
        off = end;
    }
}

fn decode_macho_seg_cmd(
    cmd: u32,
    lc: &[u8],
    is_le: bool,
    arch_file_offset: u64,
) -> Option<SegmentEntry> {
    let (vmaddr, vmsize, fileoff, filesize, initprot) = if cmd == MACHO_LC_SEGMENT_64 {
        if lc.len() < MACHO_SEG64_MIN_LEN {
            return None;
        }
        (
            read_u64_endian(lc, MACHO_SEG64_VMADDR_OFF, is_le)?,
            read_u64_endian(lc, MACHO_SEG64_VMSIZE_OFF, is_le)?,
            read_u64_endian(lc, MACHO_SEG64_FILEOFF_OFF, is_le)?,
            read_u64_endian(lc, MACHO_SEG64_FILESIZE_OFF, is_le)?,
            read_u32_endian(lc, MACHO_SEG64_INITPROT_OFF, is_le)?,
        )
    } else if cmd == MACHO_LC_SEGMENT {
        if lc.len() < MACHO_SEG32_MIN_LEN {
            return None;
        }
        (
            u64::from(read_u32_endian(lc, MACHO_SEG32_VMADDR_OFF, is_le)?),
            u64::from(read_u32_endian(lc, MACHO_SEG32_VMSIZE_OFF, is_le)?),
            u64::from(read_u32_endian(lc, MACHO_SEG32_FILEOFF_OFF, is_le)?),
            u64::from(read_u32_endian(lc, MACHO_SEG32_FILESIZE_OFF, is_le)?),
            read_u32_endian(lc, MACHO_SEG32_INITPROT_OFF, is_le)?,
        )
    } else {
        return None;
    };
    let name_raw = lc.get(MACHO_SEG_NAME_OFF..MACHO_SEG_NAME_OFF + MACHO_SEG_NAME_LEN)?;
    let name_bytes = name_raw.split(|&b| b == 0).next().unwrap_or(name_raw);
    let abs_off = fileoff.checked_add(arch_file_offset)?;
    Some(SegmentEntry {
        kind: sanitize_name(&String::from_utf8_lossy(name_bytes)),
        file_offset: format!("0x{:x}", abs_off),
        file_offset_raw: abs_off,
        file_size: filesize,
        va: format!("0x{:x}", vmaddr),
        va_raw: vmaddr,
        vsize: vmsize,
        perms: macho_perms(initprot),
    })
}

fn macho_dylinker(cmds: &[LoadCommand]) -> Option<String> {
    for lc in cmds {
        if let CommandVariant::LoadDylinker(_) = lc.command {
            return Some("LC_LOAD_DYLINKER".to_string());
        }
    }
    None
}

fn populate_macho_segments_and_sections(
    slice: &[u8],
    macho: &MachO<'_>,
    arch_file_offset: u64,
    opts: ParseOptions,
    budget: &mut usize,
    info: &mut ContainerInfo,
) {
    for seg in &macho.segments {
        let seg_name = seg
            .name()
            .map(sanitize_name)
            .unwrap_or_else(|_| "<segment>".to_string());
        if seg_name == "__TEXT" && info.image_base.is_none() {
            info.image_base = Some(seg.vmaddr);
        }
        let abs_seg_off = seg.fileoff.checked_add(arch_file_offset).unwrap_or(seg.fileoff);
        if info.segments.len() >= MAX_SEGMENTS {
            info.segments_truncated = true;
        } else {
            info.segments.push(SegmentEntry {
                kind: seg_name.clone(),
                file_offset: format!("0x{:x}", abs_seg_off),
                file_offset_raw: abs_seg_off,
                file_size: seg.filesize,
                va: format!("0x{:x}", seg.vmaddr),
                va_raw: seg.vmaddr,
                vsize: seg.vmsize,
                perms: macho_perms(seg.initprot),
            });
        }
        populate_macho_seg_sections(
            slice,
            seg,
            &seg_name,
            arch_file_offset,
            opts,
            budget,
            info,
        );
    }
}

fn populate_macho_seg_sections(
    slice: &[u8],
    seg: &goblin::mach::segment::Segment<'_>,
    seg_name: &str,
    arch_file_offset: u64,
    opts: ParseOptions,
    budget: &mut usize,
    info: &mut ContainerInfo,
) {
    let Ok(secs) = seg.sections() else {
        return;
    };
    for (sec, _) in secs {
        if info.sections.len() >= MAX_SECTIONS {
            info.sections_truncated = true;
            break;
        }
        let sec_name = sec
            .name()
            .map(sanitize_name)
            .unwrap_or_else(|_| "<section>".to_string());
        let sec_ty = sec.flags & MACHO_SECTION_TYPE_MASK;
        let is_unbacked = matches!(
            sec_ty,
            MACHO_S_ZEROFILL | MACHO_S_GB_ZEROFILL | MACHO_S_THREAD_LOCAL_ZEROFILL
        ) || seg.filesize == 0;
        let rel_off = u64::from(sec.offset);
        let abs_off = if is_unbacked {
            0
        } else {
            rel_off.checked_add(arch_file_offset).unwrap_or(rel_off)
        };
        let file_size = if is_unbacked { 0 } else { sec.size };
        let entropy = if opts.compute_section_entropy {
            section_entropy_budgeted(slice, rel_off, file_size, is_unbacked, budget)
        } else {
            None
        };
        info.sections.push(SectionEntry {
            name: format!("{},{}", seg_name, sec_name),
            file_offset: format!("0x{:x}", abs_off),
            file_offset_raw: abs_off,
            file_size,
            va: format!("0x{:x}", sec.addr),
            va_raw: sec.addr,
            rva_raw: 0,
            vsize: sec.size,
            perms: macho_perms(seg.initprot),
            entropy,
            is_unbacked,
            is_alloc: true,
        });
    }
}

fn populate_macho_symbols(macho: &MachO<'_>, info: &mut ContainerInfo) {
    if let Ok(imports) = macho.imports() {
        for imp in imports {
            if info.imports.len() >= MAX_SYMBOLS {
                info.imports_truncated = true;
                break;
            }
            info.imports.push(sanitize_name(imp.name));
        }
    }
    if let Ok(exports) = macho.exports() {
        for exp in exports {
            if info.exports.len() >= MAX_SYMBOLS {
                info.exports_truncated = true;
                break;
            }
            info.exports.push(sanitize_name(&exp.name));
        }
    }
}

pub(crate) fn macho_cpu_name(cpu: u32) -> &'static str {
    match cpu {
        cputype::CPU_TYPE_X86 => "x86",
        cputype::CPU_TYPE_X86_64 => "x86_64",
        cputype::CPU_TYPE_ARM => "arm",
        cputype::CPU_TYPE_ARM64 => "aarch64",
        cputype::CPU_TYPE_POWERPC => "ppc",
        cputype::CPU_TYPE_POWERPC64 => "ppc64",
        _ => "unknown",
    }
}

pub(crate) fn macho_filetype_name(ft: u32) -> &'static str {
    match ft {
        mach_hdr::MH_OBJECT => "MH_OBJECT",
        mach_hdr::MH_EXECUTE => "MH_EXECUTE",
        mach_hdr::MH_DYLIB => "MH_DYLIB",
        mach_hdr::MH_BUNDLE => "MH_BUNDLE",
        mach_hdr::MH_CORE => "MH_CORE",
        _ => "MH_OTHER",
    }
}

pub(crate) fn macho_perms(prot: u32) -> String {
    let mut s = String::with_capacity(PERMS_LEN);
    s.push(if (prot & MACHO_VM_PROT_READ) != 0 { 'R' } else { '-' });
    s.push(if (prot & MACHO_VM_PROT_WRITE) != 0 { 'W' } else { '-' });
    s.push(if (prot & MACHO_VM_PROT_EXEC) != 0 { 'X' } else { '-' });
    s
}

/// Bounded manual Unix `ar` member header walker capped at `MAX_ARCHIVE_MEMBERS` so
/// neither 16 MiB empty-member bombs nor truncated `.a` prefixes ever OOM or fail blank.
pub fn parse_archive_bounded(bytes: &[u8]) -> ContainerInfo {
    let mut info = ContainerInfo::none();
    info.kind = ContainerKind::Archive;
    info.file_type = Some("Unix ar archive".to_string());
    let mut pos = AR_MAGIC_LEN;
    let mut truncated = false;
    while pos < bytes.len() {
        let Some(hdr) = bytes.get(pos..pos.saturating_add(AR_HDR_LEN)) else {
            truncated = true;
            break;
        };
        if &hdr[AR_FMAG_OFF..AR_HDR_LEN] != b"`\n" {
            truncated = true;
            break;
        }
        if info.archive_members.len() >= MAX_ARCHIVE_MEMBERS {
            truncated = true;
            break;
        }
        let raw_name = String::from_utf8_lossy(&hdr[..AR_NAME_LEN]);
        let name = raw_name.trim_end().trim_end_matches('/');
        if !name.is_empty() && name != "/" && name != "//" {
            info.archive_members.push(sanitize_name(name));
        }
        let size_str = String::from_utf8_lossy(&hdr[AR_SIZE_OFF..AR_SIZE_END]);
        let Ok(member_size) = size_str.trim().parse::<usize>() else {
            truncated = true;
            break;
        };
        let Some(next) = pos
            .checked_add(AR_HDR_LEN)
            .and_then(|p| p.checked_add(member_size))
        else {
            truncated = true;
            break;
        };
        pos = next.saturating_add(next & 1);
    }
    if truncated {
        info.parse_warning = Some(
            "Archive member list truncated or bounded at safety cap".to_string(),
        );
    }
    info
}

// Keep U64_LEN import satisfied across builds
#[allow(dead_code)]
const _MACHO_U64_CHECK: usize = U64_LEN;
