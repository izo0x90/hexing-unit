//! Function prologue scanner (bounded verification budget, `detail=false`) and canonical
//! two-phase local basic-block CFG builder (exact-boundary splitting, MIPS delay slots,
//! self-loop and overlapping-target safety, flat Pure-TOON tabular output).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use capstone::Capstone;
use hexing_plugin_sdk::text::sanitize_single_line_text;
use serde::Serialize;

use crate::arch::{
    ARM32_PUSH_LR_MASK, ARM32_PUSH_LR_VAL, ARM64_PACIASP, ARM64_PACIBSP, ARM64_STP_FP_LR_MASK,
    ARM64_STP_FP_LR_OFF, ARM64_STP_FP_LR_PRE, ArchKind, MIPS_ADDIU_SP_NEG_MASK,
    MIPS_ADDIU_SP_NEG_VAL, MIPS64_DADDIU_SP_NEG_VAL, RISCV_ADDI_SP_NEG_MASK,
    RISCV_ADDI_SP_NEG_VAL, RVC_ADDI16SP_NEG_MASK, RVC_ADDI16SP_NEG_VAL, SyntaxKind,
    THUMB_PUSH_LR_MASK, THUMB_PUSH_LR_VAL, THUMB32_PUSH_W_HW1, THUMB32_PUSH_W_LR_VAL,
    THUMB32_PUSH_W_MASK, X86_32_ENDBR32, X86_32_PUSH_EBP_MOV_ESP, X86_32_PUSH_EBP_MOV_ESP_ALT,
    X86_64_ENDBR64, X86_64_PUSH_RBP_MOV_RSP, X86_64_PUSH_RBP_MOV_RSP_ALT,
    X86_64_PUSH_RBP_SUB_RSP_LEN, X86_64_PUSH_RBP_SUB_RSP_PREFIX, X86_64_SUB_RSP_IMM8_IDX,
    X86_64_SUB_RSP_MAX_POS_IMM8, build_capstone,
};
use crate::container::DetectedContainer;
use crate::decode::{DecodedInsn, InsnKind, MAX_DISASM_SLICE_BYTES, disassemble_with_cs};

pub const DEFAULT_PROLOGUE_LIMIT: usize = 64;
pub const MAX_PROLOGUE_LIMIT: usize = 256;
pub const MAX_PROLOGUE_SCAN_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_PROLOGUE_VERIFY_ATTEMPTS: usize = 4096;
pub(crate) const PROLOGUE_PREVIEW_BYTES: usize = 32;
const PROLOGUE_PREVIEW_INSNS: usize = 2;

pub const DEFAULT_CFG_BLOCKS: usize = 32;
pub const MAX_CFG_BLOCKS: usize = 64;
const MAX_CFG_INSNS_PER_BLOCK: usize = 64;
const MAX_CFG_TOTAL_INSNS: usize = 512;
const HALFWORD_BYTES: usize = 2;
pub(crate) const WORD_BYTES: usize = 4;

/// Flat Pure-TOON serializable prologue hit.
#[derive(Debug, Clone, Serialize)]
pub struct PrologueHit {
    pub file_offset: String,
    pub va: String,
    pub region: String,
    pub pattern: &'static str,
    pub preview: String,
}

/// Complete prologue scan result.
#[derive(Debug, Clone)]
pub struct PrologueScanOutput {
    pub scanned_bytes: usize,
    pub truncated: bool,
    pub warning: Option<String>,
    pub hits: Vec<PrologueHit>,
}

struct ScanRange {
    name: String,
    slice_start: usize,
    slice_end: usize,
    base_va: Option<u64>,
}

struct ScanPlan {
    ranges: Vec<ScanRange>,
    clipped: bool,
    warning: Option<String>,
}

/// Scans executable container regions (or raw slice) for verified multi-arch function prologues.
pub fn find_prologues(
    bytes: &[u8],
    slice_offset: u64,
    arch: ArchKind,
    detected: &DetectedContainer,
    base_va_override: Option<u64>,
    max_results: usize,
) -> Result<PrologueScanOutput, String> {
    let limit = max_results.clamp(1, MAX_PROLOGUE_LIMIT);
    let capped_bytes = &bytes[..bytes.len().min(MAX_PROLOGUE_SCAN_BYTES)];
    let syntax = SyntaxKind::resolve(arch, None)?;
    let cs = build_capstone(arch, syntax, false)?;

    let mut warning = None;
    let effective_override = match base_va_override {
        Some(va) if arch.is_thumb() && (va & 1) == 1 => {
            append_cfg_warn(&mut warning, "Thumb base_va had odd LSB bit 0 set; masked to even address");
            Some(va & !1)
        }
        other => other,
    };

    let plan = build_scan_ranges(capped_bytes, slice_offset, detected, effective_override);
    if let Some(w) = plan.warning {
        append_cfg_warn(&mut warning, &w);
    }
    let mut hits = Vec::new();
    let mut scanned_bytes = 0usize;
    let mut verify_attempts = 0usize;
    let mut truncated = bytes.len() > MAX_PROLOGUE_SCAN_BYTES || plan.clipped;

    for range in &plan.ranges {
        if hits.len() >= limit {
            truncated = true;
            break;
        }
        if verify_attempts >= MAX_PROLOGUE_VERIFY_ATTEMPTS {
            truncated = true;
            append_cfg_warn(&mut warning, "prologue verification budget (4096 candidates) exhausted");
            break;
        }
        scanned_bytes = scanned_bytes.saturating_add(scan_single_range(
            &cs,
            capped_bytes,
            slice_offset,
            arch,
            range,
            limit,
            &mut hits,
            &mut verify_attempts,
            &mut truncated,
            &mut warning,
        ));
    }

    Ok(PrologueScanOutput { scanned_bytes, truncated, warning, hits })
}

#[allow(clippy::too_many_arguments)]
fn scan_single_range(
    cs: &Capstone,
    capped_bytes: &[u8],
    slice_offset: u64,
    arch: ArchKind,
    range: &ScanRange,
    limit: usize,
    hits: &mut Vec<PrologueHit>,
    verify_attempts: &mut usize,
    truncated: &mut bool,
    warning: &mut Option<String>,
) -> usize {
    let step = arch.insn_align();
    let mut pos = range.slice_start;
    let mut suppress_frame_at: Option<usize> = None;

    while pos < range.slice_end {
        if hits.len() >= limit {
            *truncated = true;
            break;
        }
        if *verify_attempts >= MAX_PROLOGUE_VERIFY_ATTEMPTS {
            *truncated = true;
            append_cfg_warn(warning, "prologue verification budget (4096 candidates) exhausted");
            break;
        }
        if let Some((pat, is_landing_pad)) =
            match_prologue_pattern(arch, &capped_bytes[pos..range.slice_end])
        {
            if !is_landing_pad && suppress_frame_at == Some(pos) {
                pos = pos.saturating_add(step);
                continue;
            }
            *verify_attempts += 1;
            let file_off = slice_offset.saturating_add(pos as u64);
            let va = range
                .base_va
                .map(|b| b.saturating_add((pos - range.slice_start) as u64))
                .unwrap_or(file_off);
            let preview_end = pos.saturating_add(PROLOGUE_PREVIEW_BYTES).min(range.slice_end);
            if let Some(preview) = verify_prologue_preview(cs, &capped_bytes[pos..preview_end], va) {
                hits.push(PrologueHit {
                    file_offset: format!("0x{:x}", file_off),
                    va: format!("0x{:x}", va),
                    region: range.name.clone(),
                    pattern: pat,
                    preview,
                });
                if is_landing_pad {
                    suppress_frame_at = Some(pos.saturating_add(WORD_BYTES));
                }
            }
        }
        pos = pos.saturating_add(step);
    }
    pos.min(range.slice_end).saturating_sub(range.slice_start)
}

fn build_scan_ranges(
    capped_bytes: &[u8],
    slice_offset: u64,
    detected: &DetectedContainer,
    base_va_override: Option<u64>,
) -> ScanPlan {
    if slice_offset == 0 && base_va_override.is_none() && !detected.code_regions.is_empty() {
        let mut out = Vec::new();
        let mut clipped = false;
        for reg in &detected.code_regions {
            let Ok(start) = usize::try_from(reg.file_offset) else {
                clipped = true;
                continue;
            };
            if start >= capped_bytes.len() {
                clipped = true;
                continue;
            }
            let full_end = usize::try_from(reg.size)
                .ok()
                .and_then(|sz| start.checked_add(sz));
            let end = match full_end {
                Some(e) if e <= capped_bytes.len() => e,
                _ => {
                    clipped = true;
                    capped_bytes.len()
                }
            };
            if end > start {
                out.push(ScanRange {
                    name: reg.name.clone(),
                    slice_start: start,
                    slice_end: end,
                    base_va: Some(reg.va),
                });
            }
        }
        if out.is_empty() {
            return ScanPlan {
                ranges: Vec::new(),
                clipped: true,
                warning: Some(
                    "all container executable code regions lie beyond the read slice; pass an explicit offset or increase max_read_bytes".to_string(),
                ),
            };
        }
        let warning = clipped.then(|| {
            "one or more executable code regions extended beyond the read slice".to_string()
        });
        return ScanPlan { ranges: out, clipped, warning };
    }
    let resolved_va =
        base_va_override.or_else(|| detected.map_file_offset_to_va(slice_offset));
    ScanPlan {
        ranges: vec![ScanRange {
            name: "raw".to_string(),
            slice_start: 0,
            slice_end: capped_bytes.len(),
            base_va: resolved_va,
        }],
        clipped: false,
        warning: None,
    }
}

pub(crate) fn verify_prologue_preview(cs: &Capstone, window: &[u8], va: u64) -> Option<String> {
    let insns = cs.disasm_count(window, va, PROLOGUE_PREVIEW_INSNS).ok()?;
    if insns.is_empty() {
        return None;
    }
    let parts: Vec<String> = insns
        .iter()
        .map(|i| {
            let mnem = i.mnemonic().unwrap_or("");
            let ops = i.op_str().unwrap_or("");
            if ops.is_empty() {
                sanitize_single_line_text(mnem)
            } else {
                sanitize_single_line_text(&format!("{} {}", mnem, ops))
            }
        })
        .collect();
    Some(parts.join("; "))
}

fn read_u16_le(s: &[u8], off: usize) -> Option<u16> {
    let arr: [u8; HALFWORD_BYTES] = s.get(off..off.checked_add(HALFWORD_BYTES)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u32_endian(s: &[u8], le: bool) -> Option<u32> {
    let arr: [u8; WORD_BYTES] = s.get(0..WORD_BYTES)?.try_into().ok()?;
    Some(if le { u32::from_le_bytes(arr) } else { u32::from_be_bytes(arr) })
}

pub(crate) fn match_prologue_pattern(arch: ArchKind, slice: &[u8]) -> Option<(&'static str, bool)> {
    match arch {
        ArchKind::X86_64 => match_x86_64_prologue(slice),
        ArchKind::X86 | ArchKind::X86_16 => match_x86_32_prologue(slice),
        ArchKind::Arm64 => match_arm64_prologue(slice),
        ArchKind::Arm => match_arm32_prologue(slice).map(|p| (p, false)),
        ArchKind::Thumb => match_thumb_prologue(slice).map(|p| (p, false)),
        ArchKind::RiscV64 | ArchKind::RiscV32 => match_riscv_prologue(slice).map(|p| (p, false)),
        ArchKind::Mips32 | ArchKind::Mips64 => match_mips_prologue(slice, true).map(|p| (p, false)),
        ArchKind::Mips32Be | ArchKind::Mips64Be => match_mips_prologue(slice, false).map(|p| (p, false)),
    }
}

fn match_x86_64_prologue(s: &[u8]) -> Option<(&'static str, bool)> {
    if s.starts_with(&X86_64_ENDBR64) {
        return Some(("endbr64", true));
    }
    if s.starts_with(&X86_64_PUSH_RBP_MOV_RSP) || s.starts_with(&X86_64_PUSH_RBP_MOV_RSP_ALT) {
        return Some(("push rbp; mov rbp, rsp", false));
    }
    if s.len() >= X86_64_PUSH_RBP_SUB_RSP_LEN
        && s.starts_with(&X86_64_PUSH_RBP_SUB_RSP_PREFIX)
        && s[X86_64_SUB_RSP_IMM8_IDX] > 0
        && s[X86_64_SUB_RSP_IMM8_IDX] <= X86_64_SUB_RSP_MAX_POS_IMM8
    {
        return Some(("push rbp; sub rsp, imm8", false));
    }
    None
}

fn match_x86_32_prologue(s: &[u8]) -> Option<(&'static str, bool)> {
    if s.starts_with(&X86_32_ENDBR32) {
        return Some(("endbr32", true));
    }
    if s.starts_with(&X86_32_PUSH_EBP_MOV_ESP) || s.starts_with(&X86_32_PUSH_EBP_MOV_ESP_ALT) {
        return Some(("push ebp; mov ebp, esp", false));
    }
    None
}

fn match_arm64_prologue(s: &[u8]) -> Option<(&'static str, bool)> {
    let w = read_u32_endian(s, true)?;
    if w == ARM64_PACIASP || w == ARM64_PACIBSP {
        return Some(("paciasp/pacibsp", true));
    }
    if (w & ARM64_STP_FP_LR_MASK) == ARM64_STP_FP_LR_PRE {
        return Some(("stp x29, x30, [sp, #-imm]!", false));
    }
    if (w & ARM64_STP_FP_LR_MASK) == ARM64_STP_FP_LR_OFF {
        return Some(("stp x29, x30, [sp, #imm]", false));
    }
    None
}

fn match_arm32_prologue(s: &[u8]) -> Option<&'static str> {
    let w = read_u32_endian(s, true)?;
    if (w & ARM32_PUSH_LR_MASK) == ARM32_PUSH_LR_VAL {
        return Some("push {..., lr}");
    }
    None
}

fn match_thumb_prologue(s: &[u8]) -> Option<&'static str> {
    let hw = read_u16_le(s, 0)?;
    if (hw & THUMB_PUSH_LR_MASK) == THUMB_PUSH_LR_VAL {
        return Some("thumb push {..., lr}");
    }
    if hw == THUMB32_PUSH_W_HW1
        && let Some(hw2) = read_u16_le(s, HALFWORD_BYTES)
        && (hw2 & THUMB32_PUSH_W_MASK) == THUMB32_PUSH_W_LR_VAL
    {
        return Some("thumb32 push.w {..., lr}");
    }
    None
}

fn match_riscv_prologue(s: &[u8]) -> Option<&'static str> {
    if let Some(w) = read_u32_endian(s, true)
        && (w & RISCV_ADDI_SP_NEG_MASK) == RISCV_ADDI_SP_NEG_VAL
    {
        return Some("addi sp, sp, -imm");
    }
    if let Some(hw) = read_u16_le(s, 0)
        && (hw & RVC_ADDI16SP_NEG_MASK) == RVC_ADDI16SP_NEG_VAL
    {
        return Some("c.addi16sp sp, -imm");
    }
    None
}

fn match_mips_prologue(s: &[u8], le: bool) -> Option<&'static str> {
    let w = read_u32_endian(s, le)?;
    let masked = w & MIPS_ADDIU_SP_NEG_MASK;
    if masked == MIPS_ADDIU_SP_NEG_VAL {
        return Some("addiu $sp, $sp, -imm");
    }
    if masked == MIPS64_DADDIU_SP_NEG_VAL {
        return Some("daddiu $sp, $sp, -imm");
    }
    None
}

// ---------- Canonical Two-Phase Basic-Block CFG Builder ----------

/// Flat Pure-TOON serializable basic block DTO.
#[derive(Debug, Clone, Serialize)]
pub struct BasicBlockDto {
    pub id: String,
    pub start_offset: String,
    pub end_offset: String,
    pub start_va: String,
    pub end_va: String,
    pub insn_count: usize,
    pub terminator: &'static str,
    pub call_count: usize,
    pub overlapping: bool,
    pub first_insn: String,
    pub last_insn: String,
}

/// Flat Pure-TOON serializable CFG edge DTO.
#[derive(Debug, Clone, Serialize)]
pub struct CfgEdgeDto {
    pub from: String,
    pub to: String,
    pub kind: &'static str,
    pub target_va: String,
    pub in_slice: bool,
}

/// Complete local CFG recovery output.
#[derive(Debug, Clone)]
pub struct CfgOutput {
    pub blocks: Vec<BasicBlockDto>,
    pub edges: Vec<CfgEdgeDto>,
    pub truncated: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
struct RawEdge {
    kind: &'static str,
    target_rel: Option<usize>,
    target_va: u64,
    in_slice: bool,
}

#[derive(Debug, Clone)]
struct RawBlock {
    start_rel: usize,
    end_rel: usize,
    insns: Vec<DecodedInsn>,
    terminator: &'static str,
    edges: Vec<RawEdge>,
    overlapping: bool,
}

/// Builds a bounded, canonical local basic-block CFG starting at `bytes[0]` (`base_va`).
pub fn build_basic_blocks(
    bytes: &[u8],
    slice_offset: u64,
    base_va: u64,
    arch: ArchKind,
    syntax: SyntaxKind,
    max_blocks: usize,
) -> Result<CfgOutput, String> {
    let cap_blocks = max_blocks.clamp(1, MAX_CFG_BLOCKS);
    let mut warning: Option<String> = None;
    let effective_base_va = if arch.is_thumb() && (base_va & 1) == 1 {
        warning = Some("Thumb base_va had odd LSB bit 0 set; masked to even address".to_string());
        base_va & !1
    } else {
        base_va
    };
    let va_headroom = usize::try_from(u64::MAX.saturating_sub(effective_base_va)).unwrap_or(usize::MAX);
    let work_len = bytes.len().min(MAX_DISASM_SLICE_BYTES).min(va_headroom);
    if work_len < bytes.len() && va_headroom < bytes.len().min(MAX_DISASM_SLICE_BYTES) {
        append_cfg_warn(&mut warning, "CFG clamped to prevent 64-bit VA wraparound");
    }
    let work = &bytes[..work_len];
    if work.is_empty() {
        return Ok(CfgOutput {
            blocks: Vec::new(),
            edges: Vec::new(),
            truncated: !bytes.is_empty(),
            warning,
        });
    }

    let cs = build_capstone(arch, syntax, true)?;
    let (mut blocks, leaders, mut truncated) = walk_cfg_worklist(
        &cs,
        work,
        slice_offset,
        effective_base_va,
        arch,
        cap_blocks,
        &mut warning,
    )?;

    split_blocks_at_interior_leaders(
        &mut blocks,
        &leaders,
        effective_base_va,
        cap_blocks,
        &mut truncated,
        &mut warning,
    );

    let (block_dtos, edge_dtos) = serialize_cfg(&blocks, slice_offset, effective_base_va);
    Ok(CfgOutput {
        blocks: block_dtos,
        edges: edge_dtos,
        truncated: truncated || bytes.len() > work_len,
        warning,
    })
}

type CfgWorklistOut = (BTreeMap<usize, RawBlock>, BTreeSet<usize>, bool);

fn walk_cfg_worklist(
    cs: &Capstone,
    work: &[u8],
    slice_offset: u64,
    base_va: u64,
    arch: ArchKind,
    cap_blocks: usize,
    warning: &mut Option<String>,
) -> Result<CfgWorklistOut, String> {
    let mut blocks: BTreeMap<usize, RawBlock> = BTreeMap::new();
    let mut leaders: BTreeSet<usize> = BTreeSet::new();
    let mut visited: BTreeSet<usize> = BTreeSet::new();
    let mut decoded_starts: BTreeSet<usize> = BTreeSet::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut total_insns = 0usize;
    let mut truncated = false;

    leaders.insert(0);
    queue.push_back(0);

    while let Some(start_rel) = queue.pop_front() {
        if !visited.insert(start_rel) || decoded_starts.contains(&start_rel) {
            continue;
        }
        if blocks.len() >= cap_blocks || total_insns >= MAX_CFG_TOTAL_INSNS {
            truncated = true;
            break;
        }
        let max_insns = MAX_CFG_INSNS_PER_BLOCK.min(MAX_CFG_TOTAL_INSNS - total_insns);
        let decoded = decode_raw_block(
            cs,
            work,
            start_rel,
            slice_offset,
            base_va,
            arch,
            max_insns,
            &decoded_starts,
            &mut truncated,
            warning,
        )?;
        for insn in &decoded.insns {
            decoded_starts.insert(insn.rel_offset);
        }
        total_insns = total_insns.saturating_add(decoded.insns.len());
        for edge in &decoded.edges {
            if let Some(tgt_rel) = edge.target_rel {
                leaders.insert(tgt_rel);
                if !visited.contains(&tgt_rel) {
                    queue.push_back(tgt_rel);
                }
            }
        }
        blocks.insert(start_rel, decoded);
    }

    Ok((blocks, leaders, truncated))
}

#[allow(clippy::too_many_arguments)]
fn decode_raw_block(
    cs: &Capstone,
    work: &[u8],
    start_rel: usize,
    slice_offset: u64,
    base_va: u64,
    arch: ArchKind,
    max_insns: usize,
    decoded_starts: &BTreeSet<usize>,
    truncated: &mut bool,
    warning: &mut Option<String>,
) -> Result<RawBlock, String> {
    let fetch_count = if arch.is_mips() {
        max_insns.saturating_add(1)
    } else {
        max_insns
    };
    let dis = disassemble_with_cs(
        cs,
        &work[start_rel..],
        slice_offset.saturating_add(start_rel as u64),
        base_va.saturating_add(start_rel as u64),
        arch,
        fetch_count,
        false,
    )?;

    let mut insns = Vec::new();
    let mut edges = Vec::new();
    let mut terminator = "slice_end";
    let mut iter = dis.instructions.into_iter();

    while insns.len() < max_insns
        && let Some(mut insn) = iter.next()
    {
        insn.rel_offset = start_rel.saturating_add(insn.rel_offset);
        if !insns.is_empty() && decoded_starts.contains(&insn.rel_offset) {
            edges.push(RawEdge {
                kind: "fallthrough",
                target_rel: Some(insn.rel_offset),
                target_va: base_va.saturating_add(insn.rel_offset as u64),
                in_slice: true,
            });
            terminator = "fallthrough";
            break;
        }
        let meta = (insn.kind, insn.target_va_raw, insn.is_indirect, insn.has_delay_slot);
        let insn_end_rel = insn.rel_offset.saturating_add(insn.len);
        insns.push(insn);
        if meta.0.terminates_block() {
            return Ok(finish_terminated_block(
                start_rel,
                insn_end_rel,
                insns,
                meta,
                work.len(),
                base_va,
                iter.next(),
                truncated,
                warning,
            ));
        }
    }

    Ok(finish_open_block(
        start_rel,
        insns,
        edges,
        terminator,
        work.len(),
        max_insns,
        truncated,
    ))
}

#[allow(clippy::too_many_arguments)]
fn finish_terminated_block(
    start_rel: usize,
    insn_end_rel: usize,
    mut insns: Vec<DecodedInsn>,
    meta: (InsnKind, Option<u64>, bool, bool),
    work_len: usize,
    base_va: u64,
    next_insn: Option<DecodedInsn>,
    truncated: &mut bool,
    warning: &mut Option<String>,
) -> RawBlock {
    let (kind, target_va, is_indirect, has_delay_slot) = meta;
    let mut block_end_rel = insn_end_rel;
    let mut fallthrough_rel = insn_end_rel;
    if has_delay_slot {
        if let Some(mut delay) = next_insn {
            delay.rel_offset = start_rel.saturating_add(delay.rel_offset);
            block_end_rel = delay.rel_offset.saturating_add(delay.len);
            fallthrough_rel = block_end_rel;
            insns.push(delay);
        } else {
            fallthrough_rel = insn_end_rel.saturating_add(WORD_BYTES);
            block_end_rel = fallthrough_rel.min(work_len);
            if fallthrough_rel > work_len {
                *truncated = true;
                append_cfg_warn(warning, "MIPS branch delay slot truncated at slice end");
            } else {
                append_cfg_warn(warning, "MIPS branch delay slot contains undecodable bytes");
            }
        }
    }
    let mut edges = Vec::new();
    let terminator = record_terminator_edges(
        kind,
        target_va,
        is_indirect,
        fallthrough_rel,
        work_len,
        base_va,
        &mut edges,
    );
    RawBlock {
        start_rel,
        end_rel: block_end_rel,
        insns,
        terminator,
        edges,
        overlapping: false,
    }
}

fn finish_open_block(
    start_rel: usize,
    insns: Vec<DecodedInsn>,
    edges: Vec<RawEdge>,
    mut terminator: &'static str,
    work_len: usize,
    max_insns: usize,
    truncated: &mut bool,
) -> RawBlock {
    let end_rel = insns
        .last()
        .map(|i| i.rel_offset.saturating_add(i.len))
        .unwrap_or(start_rel);
    if insns.is_empty() {
        terminator = "invalid";
    } else if terminator == "slice_end" && end_rel < work_len {
        if insns.len() >= max_insns {
            *truncated = true;
            terminator = "max_insns";
        } else {
            terminator = "invalid";
        }
    }
    RawBlock {
        start_rel,
        end_rel,
        insns,
        terminator,
        edges,
        overlapping: false,
    }
}

fn record_terminator_edges(
    kind: InsnKind,
    target_va: Option<u64>,
    is_indirect: bool,
    fallthrough_rel: usize,
    work_len: usize,
    base_va: u64,
    edges: &mut Vec<RawEdge>,
) -> &'static str {
    if !is_indirect && let Some(tgt_va) = target_va {
        let tgt_rel = va_to_slice_rel(tgt_va, base_va, work_len);
        edges.push(RawEdge {
            kind: if kind == InsnKind::CondJump { "branch_true" } else { "jump" },
            target_rel: tgt_rel,
            target_va: tgt_va,
            in_slice: tgt_rel.is_some(),
        });
    }
    if matches!(kind, InsnKind::CondJump | InsnKind::CondRet) {
        let in_slice = fallthrough_rel < work_len;
        edges.push(RawEdge {
            kind: "fallthrough",
            target_rel: in_slice.then_some(fallthrough_rel),
            target_va: base_va.saturating_add(fallthrough_rel as u64),
            in_slice,
        });
    }
    if is_indirect && kind == InsnKind::Jump {
        "indirect_jump"
    } else {
        kind.as_str()
    }
}

fn va_to_slice_rel(target_va: u64, base_va: u64, work_len: usize) -> Option<usize> {
    let rel_u64 = target_va.checked_sub(base_va)?;
    if rel_u64 >= work_len as u64 {
        return None;
    }
    usize::try_from(rel_u64).ok()
}

fn find_interior_split(
    blk: &RawBlock,
    interior: &[usize],
) -> (Option<(usize, usize)>, Vec<usize>, bool) {
    let mut overlap_targets = Vec::new();
    let mut hit_delay_slot = false;
    for &cand in interior {
        if let Some(pos) = blk.insns.iter().position(|i| i.rel_offset == cand) {
            let is_delay_slot_split = pos > 0
                && pos == blk.insns.len() - 1
                && blk.insns[pos - 1].has_delay_slot
                && blk.insns[pos - 1].kind.terminates_block();
            if is_delay_slot_split {
                overlap_targets.push(cand);
                hit_delay_slot = true;
                continue;
            }
            return (Some((cand, pos)), overlap_targets, hit_delay_slot);
        }
        overlap_targets.push(cand);
    }
    (None, overlap_targets, hit_delay_slot)
}

fn mark_overlapping(
    blocks: &mut BTreeMap<usize, RawBlock>,
    start: usize,
    overlap_targets: &[usize],
    hit_delay_slot: bool,
    warning: &mut Option<String>,
) {
    if let Some(b) = blocks.get_mut(&start) {
        b.overlapping = true;
    }
    for &cand in overlap_targets {
        if let Some(b) = blocks.get_mut(&cand) {
            b.overlapping = true;
        }
    }
    let msg = if hit_delay_slot {
        "branch target points into a MIPS delay slot"
    } else {
        "overlapping mid-instruction branch target detected"
    };
    append_cfg_warn(warning, msg);
}

fn apply_block_split(
    blocks: &mut BTreeMap<usize, RawBlock>,
    start: usize,
    split_rel: usize,
    split_idx: usize,
    base_va: u64,
    cap_blocks: usize,
    truncated: &mut bool,
) -> bool {
    let target_exists = blocks.contains_key(&split_rel);
    if !target_exists && blocks.len() >= cap_blocks {
        *truncated = true;
        return false;
    }
    let Some(mut head) = blocks.remove(&start) else {
        return false;
    };
    let tail_insns = head.insns.split_off(split_idx);
    let tail_edges = std::mem::take(&mut head.edges);
    let tail_term = head.terminator;
    let tail_end = head.end_rel;

    head.end_rel = split_rel;
    head.terminator = "fallthrough";
    head.edges.push(RawEdge {
        kind: "fallthrough",
        target_rel: Some(split_rel),
        target_va: base_va.saturating_add(split_rel as u64),
        in_slice: true,
    });
    blocks.insert(start, head);

    if target_exists {
        return false;
    }
    blocks.insert(
        split_rel,
        RawBlock {
            start_rel: split_rel,
            end_rel: tail_end,
            insns: tail_insns,
            terminator: tail_term,
            edges: tail_edges,
            overlapping: false,
        },
    );
    true
}

fn split_blocks_at_interior_leaders(
    blocks: &mut BTreeMap<usize, RawBlock>,
    leaders: &BTreeSet<usize>,
    base_va: u64,
    cap_blocks: usize,
    truncated: &mut bool,
    warning: &mut Option<String>,
) {
    let mut pending: Vec<usize> = blocks.keys().copied().collect();
    let mut idx = 0usize;
    while idx < pending.len() {
        let start = pending[idx];
        idx += 1;
        let Some(blk) = blocks.get(&start) else {
            continue;
        };
        if blk.end_rel <= start.saturating_add(1) {
            continue;
        }
        let interior: Vec<usize> = leaders
            .range((start.saturating_add(1))..blk.end_rel)
            .copied()
            .collect();
        if interior.is_empty() {
            continue;
        }
        let (exact_split, overlap_targets, hit_delay_slot) = find_interior_split(blk, &interior);
        if !overlap_targets.is_empty() {
            mark_overlapping(blocks, start, &overlap_targets, hit_delay_slot, warning);
        }
        if let Some((split_rel, split_idx)) = exact_split
            && apply_block_split(blocks, start, split_rel, split_idx, base_va, cap_blocks, truncated)
        {
            pending.push(split_rel);
        }
    }
}

fn serialize_cfg(
    blocks: &BTreeMap<usize, RawBlock>,
    slice_offset: u64,
    base_va: u64,
) -> (Vec<BasicBlockDto>, Vec<CfgEdgeDto>) {
    let mut id_by_rel: BTreeMap<usize, String> = BTreeMap::new();
    for (idx, &rel) in blocks.keys().enumerate() {
        id_by_rel.insert(rel, format!("bb_{}", idx));
    }

    let mut block_dtos = Vec::with_capacity(blocks.len());
    let mut edge_dtos = Vec::new();
    for (&rel, blk) in blocks {
        let id = id_by_rel
            .get(&rel)
            .cloned()
            .unwrap_or_else(|| format!("bb_{}", rel));
        let call_count = blk.insns.iter().filter(|i| i.kind == InsnKind::Call).count();
        let first_insn = blk.insns.first().map(format_insn_summary).unwrap_or_default();
        let last_insn = blk.insns.last().map(format_insn_summary).unwrap_or_default();
        block_dtos.push(BasicBlockDto {
            id: id.clone(),
            start_offset: format!("0x{:x}", slice_offset.saturating_add(blk.start_rel as u64)),
            end_offset: format!("0x{:x}", slice_offset.saturating_add(blk.end_rel as u64)),
            start_va: format!("0x{:x}", base_va.saturating_add(blk.start_rel as u64)),
            end_va: format!("0x{:x}", base_va.saturating_add(blk.end_rel as u64)),
            insn_count: blk.insns.len(),
            terminator: blk.terminator,
            call_count,
            overlapping: blk.overlapping,
            first_insn,
            last_insn,
        });
        for e in &blk.edges {
            let to = e
                .target_rel
                .and_then(|r| id_by_rel.get(&r).cloned())
                .unwrap_or_else(|| format!("0x{:x}", e.target_va));
            edge_dtos.push(CfgEdgeDto {
                from: id.clone(),
                to,
                kind: e.kind,
                target_va: format!("0x{:x}", e.target_va),
                in_slice: e.in_slice,
            });
        }
    }
    (block_dtos, edge_dtos)
}

fn format_insn_summary(insn: &DecodedInsn) -> String {
    if insn.operands.is_empty() {
        insn.mnemonic.clone()
    } else {
        format!("{} {}", insn.mnemonic, insn.operands)
    }
}

pub(crate) fn append_cfg_warn(dst: &mut Option<String>, msg: &str) {
    match dst {
        Some(existing) if !existing.contains(msg) => {
            existing.push_str("; ");
            existing.push_str(msg);
        }
        Some(_) => {}
        None => *dst = Some(msg.to_string()),
    }
}
