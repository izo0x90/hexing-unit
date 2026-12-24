//! Bidirectional Virtual Address <-> File Offset mapping across ELF PT_LOAD segments,
//! PE sections + headers (with ImageBase/RVA awareness), and Mach-O segments (skipping __PAGEZERO).

use serde::Serialize;

use crate::container::{ContainerInfo, ContainerKind};

#[derive(Debug, Clone, Serialize)]
pub struct VaMapResult {
    pub direction: &'static str,
    pub input: String,
    pub found: bool,
    pub mapped: Option<String>,
    pub section: Option<String>,
    pub segment_perms: Option<String>,
    pub image_base: Option<String>,
    pub offset_in_region: Option<u64>,
    pub remaining_in_region: Option<u64>,
    pub note: Option<String>,
}

/// Maps a Virtual Address (or PE RVA when below `image_base`) to an absolute file offset.
pub fn va_to_file_offset(container: &ContainerInfo, va: u64, slice_offset: u64) -> VaMapResult {
    let input = format!("0x{:x}", va);
    let img_base_hex = container.image_base.map(|b| format!("0x{:x}", b));

    match container.kind {
        ContainerKind::Pe => map_pe_va_to_offset(container, va, slice_offset, input, img_base_hex),
        ContainerKind::Elf => map_elf_va_to_offset(container, va, slice_offset, input, img_base_hex),
        ContainerKind::MachO => {
            map_macho_va_to_offset(container, va, slice_offset, input, img_base_hex)
        }
        ContainerKind::Archive | ContainerKind::None => {
            not_found("va_to_offset", input, img_base_hex, "No executable VA layout parsed")
        }
    }
}

/// Maps an absolute file offset to a Virtual Address.
pub fn file_offset_to_va(
    container: &ContainerInfo,
    file_offset: u64,
    slice_offset: u64,
) -> VaMapResult {
    let input = format!("0x{:x}", file_offset);
    let img_base_hex = container.image_base.map(|b| format!("0x{:x}", b));
    let Some(rel_off) = file_offset.checked_sub(slice_offset) else {
        return not_found(
            "offset_to_va",
            input,
            img_base_hex,
            "file_offset lies before inspected slice_offset",
        );
    };

    match container.kind {
        ContainerKind::Pe => map_pe_offset_to_va(container, rel_off, input, img_base_hex),
        ContainerKind::Elf => map_elf_offset_to_va(container, rel_off, input, img_base_hex),
        ContainerKind::MachO => map_macho_offset_to_va(container, rel_off, input, img_base_hex),
        ContainerKind::Archive | ContainerKind::None => {
            not_found("offset_to_va", input, img_base_hex, "No executable VA layout parsed")
        }
    }
}

/// Fast VA lookup helper used to annotate extracted strings with their owning VA.
pub fn quick_offset_to_va(container: &ContainerInfo, rel_offset: u64) -> Option<String> {
    let res = file_offset_to_va(container, rel_offset, 0);
    if res.found { res.mapped } else { None }
}

fn map_elf_va_to_offset(
    c: &ContainerInfo,
    va: u64,
    slice_offset: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    let mut saw_bss = false;
    for seg in &c.segments {
        if seg.kind != "PT_LOAD" {
            continue;
        }
        let Some(delta) = va.checked_sub(seg.va_raw) else {
            continue;
        };
        let backed = seg.file_size.min(seg.vsize);
        if delta < backed {
            let Some(mapped_off) = seg
                .file_offset_raw
                .checked_add(delta)
                .and_then(|o| o.checked_add(slice_offset))
            else {
                return not_found("va_to_offset", input, img_base_hex, "Offset arithmetic overflow");
            };
            let note = if c.is_pie == Some(true) {
                Some("PIE binary: VA is relative to link-time base 0x0".to_string())
            } else {
                None
            };
            return VaMapResult {
                direction: "va_to_offset",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", mapped_off)),
                section: find_section_for_va(c, va),
                segment_perms: Some(seg.perms.clone()),
                image_base: img_base_hex,
                offset_in_region: Some(delta),
                remaining_in_region: Some(backed.saturating_sub(delta)),
                note,
            };
        }
        if delta < seg.vsize {
            saw_bss = true;
        }
    }
    let msg = if saw_bss {
        "VA lies in zero-filled memory (.bss / p_memsz > p_filesz); no file offset"
    } else {
        "VA does not fall inside any ELF PT_LOAD segment"
    };
    not_found("va_to_offset", input, img_base_hex, msg)
}

fn map_elf_offset_to_va(
    c: &ContainerInfo,
    rel_off: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    for seg in &c.segments {
        let backed = seg.file_size.min(seg.vsize);
        if seg.kind != "PT_LOAD" || backed == 0 {
            continue;
        }
        let Some(delta) = rel_off.checked_sub(seg.file_offset_raw) else {
            continue;
        };
        if delta < backed {
            let Some(va) = seg.va_raw.checked_add(delta) else {
                return not_found("offset_to_va", input, img_base_hex, "VA arithmetic overflow");
            };
            return VaMapResult {
                direction: "offset_to_va",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", va)),
                section: find_section_for_offset(c, rel_off),
                segment_perms: Some(seg.perms.clone()),
                image_base: img_base_hex,
                offset_in_region: Some(delta),
                remaining_in_region: Some(backed.saturating_sub(delta)),
                note: None,
            };
        }
    }
    not_found("offset_to_va", input, img_base_hex, "File offset is not mapped by any ELF PT_LOAD segment")
}

fn map_pe_va_to_offset(
    c: &ContainerInfo,
    va: u64,
    slice_offset: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    let image_base = c.image_base.unwrap_or(0);
    let (rva, interpreted_as_rva) = if let Some(sub) = va.checked_sub(image_base) {
        (sub, false)
    } else {
        (va, true)
    };

    let mut saw_unbacked = false;
    for sec in &c.sections {
        let Some(delta) = rva.checked_sub(sec.rva_raw) else {
            continue;
        };
        let effective_vsize = if sec.vsize == 0 { sec.file_size } else { sec.vsize };
        if delta >= effective_vsize {
            continue;
        }
        let backed = sec.file_size.min(effective_vsize);
        if sec.is_unbacked || backed == 0 || sec.file_offset_raw == 0 || delta >= backed {
            saw_unbacked = true;
            continue;
        }
        let Some(mapped) = sec
            .file_offset_raw
            .checked_add(delta)
            .and_then(|o| o.checked_add(slice_offset))
        else {
            return not_found("va_to_offset", input, img_base_hex, "Offset arithmetic overflow");
        };
        let note = if interpreted_as_rva {
            Some(format!("Interpreted as RVA (below image_base 0x{:x})", image_base))
        } else {
            None
        };
        return VaMapResult {
            direction: "va_to_offset",
            input,
            found: true,
            mapped: Some(format!("0x{:x}", mapped)),
            section: Some(sec.name.clone()),
            segment_perms: Some(sec.perms.clone()),
            image_base: img_base_hex,
            offset_in_region: Some(delta),
            remaining_in_region: Some(backed.saturating_sub(delta)),
            note,
        };
    }

    if let Some(res) = map_pe_headers_va(c, rva, slice_offset, image_base, interpreted_as_rva, &input, &img_base_hex) {
        return res;
    }
    let msg = if saw_unbacked {
        "PE VA/RVA lies in unbacked zero-initialized section or tail (VirtualSize > SizeOfRawData)"
    } else {
        "VA/RVA does not fall inside any PE header or section"
    };
    not_found("va_to_offset", input, img_base_hex, msg)
}

fn map_pe_headers_va(
    c: &ContainerInfo,
    rva: u64,
    slice_offset: u64,
    image_base: u64,
    interpreted_as_rva: bool,
    input: &str,
    img_base_hex: &Option<String>,
) -> Option<VaMapResult> {
    let raw_hdr_sz = c.pe_size_of_headers?;
    let min_sec_rva = c
        .sections
        .iter()
        .map(|s| s.rva_raw)
        .filter(|&r| r > 0)
        .min();
    let hdr_sz = min_sec_rva.map_or(raw_hdr_sz, |m| raw_hdr_sz.min(m));
    if rva >= hdr_sz {
        return None;
    }
    let Some(mapped) = rva.checked_add(slice_offset) else {
        return Some(not_found(
            "va_to_offset",
            input.to_string(),
            img_base_hex.clone(),
            "Offset arithmetic overflow",
        ));
    };
    let note = if interpreted_as_rva {
        Some(format!("Interpreted as RVA (below image_base 0x{:x}); lies in PE headers", image_base))
    } else {
        Some("Lies in PE headers".to_string())
    };
    Some(VaMapResult {
        direction: "va_to_offset",
        input: input.to_string(),
        found: true,
        mapped: Some(format!("0x{:x}", mapped)),
        section: Some("<PE headers>".to_string()),
        segment_perms: Some("R".to_string()),
        image_base: img_base_hex.clone(),
        offset_in_region: Some(rva),
        remaining_in_region: Some(hdr_sz.saturating_sub(rva)),
        note,
    })
}

fn map_pe_offset_to_va(
    c: &ContainerInfo,
    rel_off: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    let image_base = c.image_base.unwrap_or(0);
    for sec in &c.sections {
        let effective_vsize = if sec.vsize == 0 { sec.file_size } else { sec.vsize };
        let backed = sec.file_size.min(effective_vsize);
        if sec.is_unbacked || backed == 0 || sec.file_offset_raw == 0 {
            continue;
        }
        let Some(delta) = rel_off.checked_sub(sec.file_offset_raw) else {
            continue;
        };
        if delta < backed {
            let Some(va) = image_base
                .checked_add(sec.rva_raw)
                .and_then(|base| base.checked_add(delta))
            else {
                return not_found("offset_to_va", input, img_base_hex, "VA arithmetic overflow");
            };
            return VaMapResult {
                direction: "offset_to_va",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", va)),
                section: Some(sec.name.clone()),
                segment_perms: Some(sec.perms.clone()),
                image_base: img_base_hex,
                offset_in_region: Some(delta),
                remaining_in_region: Some(backed.saturating_sub(delta)),
                note: None,
            };
        }
    }
    if let Some(raw_hdr_sz) = c.pe_size_of_headers {
        let min_sec_off = c
            .sections
            .iter()
            .filter(|s| !s.is_unbacked && s.file_offset_raw > 0)
            .map(|s| s.file_offset_raw)
            .min();
        let hdr_sz = min_sec_off.map_or(raw_hdr_sz, |m| raw_hdr_sz.min(m));
        if rel_off < hdr_sz {
            let Some(va) = image_base.checked_add(rel_off) else {
                return not_found("offset_to_va", input, img_base_hex, "VA arithmetic overflow");
            };
            return VaMapResult {
                direction: "offset_to_va",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", va)),
                section: Some("<PE headers>".to_string()),
                segment_perms: Some("R".to_string()),
                image_base: img_base_hex,
                offset_in_region: Some(rel_off),
                remaining_in_region: Some(hdr_sz.saturating_sub(rel_off)),
                note: None,
            };
        }
    }
    not_found("offset_to_va", input, img_base_hex, "File offset is not mapped by any PE section")
}

fn map_macho_va_to_offset(
    c: &ContainerInfo,
    va: u64,
    slice_offset: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    let mut saw_zero = false;
    for seg in &c.segments {
        if seg.kind == "__PAGEZERO" {
            continue;
        }
        let Some(delta) = va.checked_sub(seg.va_raw) else {
            continue;
        };
        let backed = seg.file_size.min(seg.vsize);
        if delta < backed {
            let Some(mapped) = seg
                .file_offset_raw
                .checked_add(delta)
                .and_then(|o| o.checked_add(slice_offset))
            else {
                return not_found("va_to_offset", input, img_base_hex, "Offset arithmetic overflow");
            };
            return VaMapResult {
                direction: "va_to_offset",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", mapped)),
                section: find_section_for_va(c, va).or_else(|| Some(seg.kind.clone())),
                segment_perms: Some(seg.perms.clone()),
                image_base: img_base_hex,
                offset_in_region: Some(delta),
                remaining_in_region: Some(backed.saturating_sub(delta)),
                note: None,
            };
        }
        if delta < seg.vsize {
            saw_zero = true;
        }
    }
    let msg = if saw_zero {
        "VA lies in zero-filled Mach-O segment or tail (vmsize > filesize); no file offset"
    } else {
        "VA does not fall inside any file-backed Mach-O segment"
    };
    not_found("va_to_offset", input, img_base_hex, msg)
}

fn map_macho_offset_to_va(
    c: &ContainerInfo,
    rel_off: u64,
    input: String,
    img_base_hex: Option<String>,
) -> VaMapResult {
    for seg in &c.segments {
        let backed = seg.file_size.min(seg.vsize);
        if seg.kind == "__PAGEZERO" || backed == 0 {
            continue;
        }
        let Some(delta) = rel_off.checked_sub(seg.file_offset_raw) else {
            continue;
        };
        if delta < backed {
            let Some(va) = seg.va_raw.checked_add(delta) else {
                return not_found("offset_to_va", input, img_base_hex, "VA arithmetic overflow");
            };
            return VaMapResult {
                direction: "offset_to_va",
                input,
                found: true,
                mapped: Some(format!("0x{:x}", va)),
                section: find_section_for_offset(c, rel_off).or_else(|| Some(seg.kind.clone())),
                segment_perms: Some(seg.perms.clone()),
                image_base: img_base_hex,
                offset_in_region: Some(delta),
                remaining_in_region: Some(backed.saturating_sub(delta)),
                note: None,
            };
        }
    }
    not_found("offset_to_va", input, img_base_hex, "File offset is not mapped by any Mach-O segment")
}

fn find_section_for_va(c: &ContainerInfo, va: u64) -> Option<String> {
    c.sections
        .iter()
        .find(|s| {
            s.is_alloc
                && !s.is_unbacked
                && s.va_raw <= va
                && va
                    .checked_sub(s.va_raw)
                    .is_some_and(|d| d < s.vsize.max(s.file_size))
        })
        .map(|s| s.name.clone())
}

fn find_section_for_offset(c: &ContainerInfo, rel_off: u64) -> Option<String> {
    c.sections
        .iter()
        .find(|s| {
            !s.is_unbacked
                && s.file_size > 0
                && s.file_offset_raw <= rel_off
                && rel_off
                    .checked_sub(s.file_offset_raw)
                    .is_some_and(|d| d < s.file_size)
        })
        .map(|s| s.name.clone())
}

fn not_found(
    direction: &'static str,
    input: String,
    image_base: Option<String>,
    note: &str,
) -> VaMapResult {
    VaMapResult {
        direction,
        input,
        found: false,
        mapped: None,
        section: None,
        segment_perms: None,
        image_base,
        offset_in_region: None,
        remaining_in_region: None,
        note: Some(note.to_string()),
    }
}
