//! Multi-architecture Capstone 0.14 instruction decoder, manual skip-data loop (preserving full
//! `insn_detail()`), per-arch control-flow classifier, and direct branch/RIP-relative resolver.

use capstone::arch::arm::{ArmCC, ArmInsn, ArmOperandType, ArmReg};
use capstone::arch::arm64::{Arm64CC, Arm64Insn, Arm64OperandType};
use capstone::arch::mips::{MipsInsn, MipsOperand, MipsReg};
use capstone::arch::riscv::{RiscVInsn, RiscVOperand, RiscVReg};
use capstone::arch::x86::{X86Insn, X86OperandType, X86Reg};
use capstone::prelude::*;
use capstone::{Capstone, Insn, InsnDetail, RegId};
use hexing_plugin_sdk::text::sanitize_single_line_text;
use serde::Serialize;

use crate::arch::{ArchKind, SyntaxKind, build_capstone};

pub const DEFAULT_DISASM_COUNT: usize = 32;
pub const MAX_DISASM_COUNT: usize = 256;
pub const MAX_DISASM_SLICE_BYTES: usize = 64 * 1024;
const MIPS_JUMP_LOW_MASK: u64 = 0x0FFF_FFFF;
const ADDR_MASK_32: u64 = 0xFFFF_FFFF;
const HEX_CHARS_PER_BYTE: usize = 3;
const HEX_HI_NIBBLE_SHIFT: u8 = 4;
const MIPS_DELAY_SLOT_BYTES: u64 = 4;
const X86_INT_BREAKPOINT: i64 = 3;
const X86_INT_FASTFAIL: i64 = 0x29;
const ARM32_SP_POP_IMM: i32 = 4;

/// Semantic instruction category for RE triage and CFG construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsnKind {
    Normal,
    Call,
    Jump,
    CondJump,
    Ret,
    CondRet,
    Syscall,
    Trap,
    Data,
}

impl InsnKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Call => "call",
            Self::Jump => "jump",
            Self::CondJump => "cond_jump",
            Self::Ret => "ret",
            Self::CondRet => "cond_ret",
            Self::Syscall => "syscall",
            Self::Trap => "trap",
            Self::Data => "data",
        }
    }

    pub const fn terminates_block(self) -> bool {
        matches!(
            self,
            Self::Jump | Self::CondJump | Self::Ret | Self::CondRet | Self::Trap | Self::Data
        )
    }
}

/// Decoded instruction with both human/TOON-ready formatted strings and exact raw coordinates.
#[derive(Debug, Clone)]
pub struct DecodedInsn {
    pub rel_offset: usize,
    pub file_offset: u64,
    pub va_raw: u64,
    pub len: usize,
    pub bytes_hex: String,
    pub mnemonic: String,
    pub operands: String,
    pub kind: InsnKind,
    pub target_va_raw: Option<u64>,
    pub mem_ref_va_raw: Option<u64>,
    pub is_indirect: bool,
    pub has_delay_slot: bool,
}

/// Flat Pure-TOON serializable instruction DTO.
#[derive(Debug, Clone, Serialize)]
pub struct InsnDto {
    pub offset: String,
    pub va: String,
    pub len: usize,
    pub bytes: String,
    pub mnemonic: String,
    pub operands: String,
    pub kind: &'static str,
    pub target_va: String,
    pub mem_ref_va: String,
    pub is_indirect: bool,
}

impl DecodedInsn {
    pub fn to_dto(&self) -> InsnDto {
        InsnDto {
            offset: format!("0x{:x}", self.file_offset),
            va: format!("0x{:x}", self.va_raw),
            len: self.len,
            bytes: self.bytes_hex.clone(),
            mnemonic: self.mnemonic.clone(),
            operands: self.operands.clone(),
            kind: self.kind.as_str(),
            target_va: self
                .target_va_raw
                .map(|v| format!("0x{:x}", v))
                .unwrap_or_default(),
            mem_ref_va: self
                .mem_ref_va_raw
                .map(|v| format!("0x{:x}", v))
                .unwrap_or_default(),
            is_indirect: self.is_indirect,
        }
    }
}

/// Complete bounded disassembly result.
#[derive(Debug, Clone)]
pub struct DisasmOutput {
    pub instructions: Vec<DecodedInsn>,
    pub bytes_consumed: usize,
    pub truncated: bool,
    pub warning: Option<String>,
}

/// Disassembles up to `max_insns` instructions from `bytes` starting at `base_va`.
///
/// Uses Capstone with `detail=true` and `skipdata=false` and implements skip-data via an
/// explicit bounded loop so `insn_detail()` works on every valid instruction.
pub fn disassemble_slice(
    bytes: &[u8],
    slice_offset: u64,
    base_va: u64,
    arch: ArchKind,
    syntax: SyntaxKind,
    max_insns: usize,
    skip_data: bool,
) -> Result<DisasmOutput, String> {
    let cs = build_capstone(arch, syntax, true)?;
    disassemble_with_cs(&cs, bytes, slice_offset, base_va, arch, max_insns, skip_data)
}

/// Disassembles using a caller-owned `Capstone` handle (detail=true, skipdata=false).
pub fn disassemble_with_cs(
    cs: &Capstone,
    bytes: &[u8],
    slice_offset: u64,
    base_va: u64,
    arch: ArchKind,
    max_insns: usize,
    skip_data: bool,
) -> Result<DisasmOutput, String> {
    let mut warning: Option<String> = None;
    let effective_base_va = if arch.is_thumb() && (base_va & 1) == 1 {
        warning = Some("Thumb base_va had odd LSB bit 0 set; masked to even address".to_string());
        base_va & !1
    } else {
        base_va
    };

    let budget = max_insns.saturating_mul(arch.max_insn_bytes());
    let va_headroom = u64::MAX.saturating_sub(effective_base_va);
    let max_no_wrap = usize::try_from(va_headroom).unwrap_or(usize::MAX);
    let capped_len = bytes.len().min(MAX_DISASM_SLICE_BYTES).min(budget).min(max_no_wrap);
    if capped_len < bytes.len() && max_no_wrap < bytes.len().min(MAX_DISASM_SLICE_BYTES).min(budget)
    {
        append_warn(&mut warning, "decode clamped to prevent 64-bit VA wraparound");
    }
    let work = &bytes[..capped_len];
    let clamped_before_eof = capped_len < bytes.len();

    let mut out = Vec::with_capacity(max_insns.min(MAX_DISASM_COUNT));
    let mut pos = 0usize;
    while out.len() < max_insns && pos < work.len() {
        let remaining = max_insns - out.len();
        let cur_va = effective_base_va.saturating_add(pos as u64);
        let insns = cs
            .disasm_count(&work[pos..], cur_va, remaining)
            .map_err(|e| format!("Capstone disassembly error: {}", e))?;

        let decoded_in_batch = insns.len();
        for insn in insns.iter() {
            let item = decode_single_insn(cs, insn, pos, slice_offset, arch);
            pos = pos.saturating_add(item.len);
            out.push(item);
        }

        if out.len() >= max_insns || pos >= work.len() {
            break;
        }
        if clamped_before_eof && (work.len() - pos) < arch.max_insn_bytes() {
            break;
        }
        if decoded_in_batch == 0 || pos < work.len() {
            if !skip_data {
                break;
            }
            let step = arch.insn_align().min(work.len() - pos).max(1);
            out.push(make_data_insn(
                &work[pos..pos + step],
                pos,
                slice_offset.saturating_add(pos as u64),
                effective_base_va.saturating_add(pos as u64),
            ));
            pos += step;
        }
    }

    let truncated = pos < bytes.len();
    Ok(DisasmOutput {
        instructions: out,
        bytes_consumed: pos,
        truncated,
        warning,
    })
}

fn append_warn(dst: &mut Option<String>, msg: &str) {
    match dst {
        Some(s) => {
            s.push_str("; ");
            s.push_str(msg);
        }
        None => *dst = Some(msg.to_string()),
    }
}

fn format_bytes_hex(raw: &[u8]) -> String {
    let mut s = String::with_capacity(raw.len() * HEX_CHARS_PER_BYTE);
    for (idx, b) in raw.iter().enumerate() {
        if idx > 0 {
            s.push(' ');
        }
        let hi = HEX_DIGITS[(b >> HEX_HI_NIBBLE_SHIFT) as usize];
        let lo = HEX_DIGITS[(b & 0x0F) as usize];
        s.push(hi as char);
        s.push(lo as char);
    }
    s
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn make_data_insn(raw: &[u8], rel_offset: usize, file_offset: u64, va_raw: u64) -> DecodedInsn {
    let hex_str = format_bytes_hex(raw);
    let op = raw
        .iter()
        .map(|b| format!("0x{:02x}", b))
        .collect::<Vec<_>>()
        .join(", ");
    DecodedInsn {
        rel_offset,
        file_offset,
        va_raw,
        len: raw.len(),
        bytes_hex: hex_str,
        mnemonic: ".byte".to_string(),
        operands: op,
        kind: InsnKind::Data,
        target_va_raw: None,
        mem_ref_va_raw: None,
        is_indirect: false,
        has_delay_slot: false,
    }
}

struct ClassifiedInsn {
    kind: InsnKind,
    target_va: Option<u64>,
    mem_ref_va: Option<u64>,
    is_indirect: bool,
    has_delay_slot: bool,
}

impl ClassifiedInsn {
    const fn simple(kind: InsnKind) -> Self {
        Self {
            kind,
            target_va: None,
            mem_ref_va: None,
            is_indirect: false,
            has_delay_slot: false,
        }
    }
}

fn decode_single_insn(
    cs: &Capstone,
    insn: &Insn<'_>,
    rel_offset: usize,
    slice_offset: u64,
    arch: ArchKind,
) -> DecodedInsn {
    let mnemonic_raw = insn.mnemonic().unwrap_or("???");
    let operands_raw = insn.op_str().unwrap_or("");
    let classified = match cs.insn_detail(insn) {
        Ok(detail) => classify_insn(arch, insn, &detail, mnemonic_raw),
        Err(_) => ClassifiedInsn::simple(InsnKind::Normal),
    };
    DecodedInsn {
        rel_offset,
        file_offset: slice_offset.saturating_add(rel_offset as u64),
        va_raw: insn.address(),
        len: insn.len(),
        bytes_hex: format_bytes_hex(insn.bytes()),
        mnemonic: sanitize_single_line_text(mnemonic_raw),
        operands: sanitize_single_line_text(operands_raw),
        kind: classified.kind,
        target_va_raw: classified.target_va,
        mem_ref_va_raw: classified.mem_ref_va,
        is_indirect: classified.is_indirect,
        has_delay_slot: classified.has_delay_slot,
    }
}

fn classify_insn(
    arch: ArchKind,
    insn: &Insn<'_>,
    detail: &InsnDetail<'_>,
    mnemonic: &str,
) -> ClassifiedInsn {
    if arch.is_x86() {
        return classify_x86(insn, detail);
    }
    if arch == ArchKind::Arm64 {
        return classify_arm64(insn, detail);
    }
    if arch.is_arm32_or_thumb() {
        return classify_arm32(insn, detail, mnemonic);
    }
    if arch.is_riscv() {
        return classify_riscv(arch, insn, detail, mnemonic);
    }
    if arch.is_mips() {
        return classify_mips(arch, insn, detail, mnemonic);
    }
    ClassifiedInsn::simple(InsnKind::Normal)
}

// ---------- x86 / x86_64 / x86_16 ----------

fn x86_is_cond_jump(id: u32) -> bool {
    matches!(
        id,
        x if x == X86Insn::X86_INS_JAE as u32
            || x == X86Insn::X86_INS_JA as u32
            || x == X86Insn::X86_INS_JBE as u32
            || x == X86Insn::X86_INS_JB as u32
            || x == X86Insn::X86_INS_JCXZ as u32
            || x == X86Insn::X86_INS_JECXZ as u32
            || x == X86Insn::X86_INS_JE as u32
            || x == X86Insn::X86_INS_JGE as u32
            || x == X86Insn::X86_INS_JG as u32
            || x == X86Insn::X86_INS_JLE as u32
            || x == X86Insn::X86_INS_JL as u32
            || x == X86Insn::X86_INS_JNE as u32
            || x == X86Insn::X86_INS_JNO as u32
            || x == X86Insn::X86_INS_JNP as u32
            || x == X86Insn::X86_INS_JNS as u32
            || x == X86Insn::X86_INS_JO as u32
            || x == X86Insn::X86_INS_JP as u32
            || x == X86Insn::X86_INS_JRCXZ as u32
            || x == X86Insn::X86_INS_JS as u32
            || x == X86Insn::X86_INS_LOOP as u32
            || x == X86Insn::X86_INS_LOOPE as u32
            || x == X86Insn::X86_INS_LOOPNE as u32
    )
}

fn x86_rip_effective_addr(insn: &Insn<'_>, detail: &InsnDetail<'_>) -> Option<u64> {
    let arch_detail = detail.arch_detail();
    let x86 = arch_detail.x86()?;
    let next_ip = insn.address().wrapping_add(insn.len() as u64);
    for op in x86.operands() {
        if let X86OperandType::Mem(mem) = op.op_type {
            let base = mem.base().0;
            if base == X86Reg::X86_REG_RIP as u16 {
                return Some(next_ip.wrapping_add(mem.disp() as u64));
            }
            if base == X86Reg::X86_REG_EIP as u16 {
                return Some(next_ip.wrapping_add(mem.disp() as u64) & ADDR_MASK_32);
            }
        }
    }
    None
}

fn x86_int_is_trap(detail: &InsnDetail<'_>) -> bool {
    let arch_detail = detail.arch_detail();
    let Some(x86) = arch_detail.x86() else {
        return false;
    };
    matches!(
        x86.operands().next().map(|o| o.op_type),
        Some(X86OperandType::Imm(X86_INT_BREAKPOINT | X86_INT_FASTFAIL))
    )
}

fn classify_x86(insn: &Insn<'_>, detail: &InsnDetail<'_>) -> ClassifiedInsn {
    let id = insn.id().0;
    let mem_ref_va = x86_rip_effective_addr(insn, detail);

    if id == X86Insn::X86_INS_RET as u32
        || id == X86Insn::X86_INS_RETF as u32
        || id == X86Insn::X86_INS_RETFQ as u32
        || id == X86Insn::X86_INS_IRET as u32
        || id == X86Insn::X86_INS_IRETD as u32
        || id == X86Insn::X86_INS_IRETQ as u32
    {
        return ClassifiedInsn { kind: InsnKind::Ret, mem_ref_va, ..ClassifiedInsn::simple(InsnKind::Ret) };
    }
    if id == X86Insn::X86_INS_INT as u32 {
        let kind = if x86_int_is_trap(detail) { InsnKind::Trap } else { InsnKind::Syscall };
        return ClassifiedInsn { kind, mem_ref_va, ..ClassifiedInsn::simple(kind) };
    }
    if id == X86Insn::X86_INS_SYSCALL as u32 || id == X86Insn::X86_INS_SYSENTER as u32 {
        return ClassifiedInsn { kind: InsnKind::Syscall, mem_ref_va, ..ClassifiedInsn::simple(InsnKind::Syscall) };
    }
    if id == X86Insn::X86_INS_UD2 as u32
        || id == X86Insn::X86_INS_UD0 as u32
        || id == X86Insn::X86_INS_UD1 as u32
        || id == X86Insn::X86_INS_HLT as u32
        || id == X86Insn::X86_INS_INT3 as u32
        || id == X86Insn::X86_INS_INT1 as u32
    {
        return ClassifiedInsn { kind: InsnKind::Trap, mem_ref_va, ..ClassifiedInsn::simple(InsnKind::Trap) };
    }

    let kind = if id == X86Insn::X86_INS_CALL as u32 || id == X86Insn::X86_INS_LCALL as u32 {
        InsnKind::Call
    } else if id == X86Insn::X86_INS_JMP as u32 || id == X86Insn::X86_INS_LJMP as u32 {
        InsnKind::Jump
    } else if x86_is_cond_jump(id) {
        InsnKind::CondJump
    } else {
        return ClassifiedInsn { kind: InsnKind::Normal, mem_ref_va, ..ClassifiedInsn::simple(InsnKind::Normal) };
    };

    let (target_va, is_indirect) = extract_x86_branch_target(id, detail);
    ClassifiedInsn { kind, target_va, mem_ref_va, is_indirect, has_delay_slot: false }
}

fn extract_x86_branch_target(id: u32, detail: &InsnDetail<'_>) -> (Option<u64>, bool) {
    let arch_detail = detail.arch_detail();
    let Some(x86) = arch_detail.x86() else {
        return (None, false);
    };
    let mut ops = x86.operands();
    let Some(first) = ops.next() else {
        return (None, false);
    };
    let is_far = id == X86Insn::X86_INS_LJMP as u32 || id == X86Insn::X86_INS_LCALL as u32;
    if is_far && matches!(first.op_type, X86OperandType::Imm(_)) && ops.next().is_some() {
        // Far seg:off immediate jump/call: first operand is the segment selector, not a linear VA.
        return (None, false);
    }
    match first.op_type {
        X86OperandType::Imm(imm) => (Some(imm as u64), false),
        X86OperandType::Reg(_) | X86OperandType::Mem(_) => (None, true),
        _ => (None, false),
    }
}

// ---------- ARM64 / AArch64 ----------

fn arm64_last_imm(detail: &InsnDetail<'_>) -> Option<u64> {
    let arch_detail = detail.arch_detail();
    let a64 = arch_detail.arm64()?;
    let mut last_imm = None;
    for op in a64.operands() {
        if let Arm64OperandType::Imm(imm) = op.op_type {
            last_imm = Some(imm as u64);
        }
    }
    last_imm
}

fn classify_arm64(insn: &Insn<'_>, detail: &InsnDetail<'_>) -> ClassifiedInsn {
    let id = insn.id().0;
    if is_arm64_ret(id) {
        return ClassifiedInsn::simple(InsnKind::Ret);
    }
    if is_arm64_syscall(id) {
        return ClassifiedInsn::simple(InsnKind::Syscall);
    }
    if is_arm64_trap(id) {
        return ClassifiedInsn::simple(InsnKind::Trap);
    }
    if id == Arm64Insn::ARM64_INS_BL as u32 {
        return ClassifiedInsn {
            kind: InsnKind::Call,
            target_va: arm64_last_imm(detail),
            ..ClassifiedInsn::simple(InsnKind::Call)
        };
    }
    if is_arm64_indirect_call(id) {
        return ClassifiedInsn { kind: InsnKind::Call, is_indirect: true, ..ClassifiedInsn::simple(InsnKind::Call) };
    }
    if is_arm64_indirect_jump(id) {
        return ClassifiedInsn { kind: InsnKind::Jump, is_indirect: true, ..ClassifiedInsn::simple(InsnKind::Jump) };
    }
    classify_arm64_branch(id, detail)
}

fn is_arm64_ret(id: u32) -> bool {
    id == Arm64Insn::ARM64_INS_RET as u32
        || id == Arm64Insn::ARM64_INS_RETAA as u32
        || id == Arm64Insn::ARM64_INS_RETAB as u32
        || id == Arm64Insn::ARM64_INS_ERET as u32
        || id == Arm64Insn::ARM64_INS_ERETAA as u32
        || id == Arm64Insn::ARM64_INS_ERETAB as u32
}

fn is_arm64_syscall(id: u32) -> bool {
    id == Arm64Insn::ARM64_INS_SVC as u32
        || id == Arm64Insn::ARM64_INS_HVC as u32
        || id == Arm64Insn::ARM64_INS_SMC as u32
}

fn is_arm64_trap(id: u32) -> bool {
    id == Arm64Insn::ARM64_INS_BRK as u32
        || id == Arm64Insn::ARM64_INS_HLT as u32
        || id == Arm64Insn::ARM64_INS_UDF as u32
}

fn is_arm64_indirect_call(id: u32) -> bool {
    id == Arm64Insn::ARM64_INS_BLR as u32
        || id == Arm64Insn::ARM64_INS_BLRAA as u32
        || id == Arm64Insn::ARM64_INS_BLRAB as u32
        || id == Arm64Insn::ARM64_INS_BLRAAZ as u32
        || id == Arm64Insn::ARM64_INS_BLRABZ as u32
}

fn is_arm64_indirect_jump(id: u32) -> bool {
    id == Arm64Insn::ARM64_INS_BR as u32
        || id == Arm64Insn::ARM64_INS_BRAA as u32
        || id == Arm64Insn::ARM64_INS_BRAB as u32
        || id == Arm64Insn::ARM64_INS_BRAAZ as u32
        || id == Arm64Insn::ARM64_INS_BRABZ as u32
}

fn classify_arm64_branch(id: u32, detail: &InsnDetail<'_>) -> ClassifiedInsn {
    if id == Arm64Insn::ARM64_INS_B as u32 {
        let is_cond = detail.arch_detail().arm64().is_some_and(|a64| {
            !matches!(a64.cc(), Arm64CC::ARM64_CC_INVALID | Arm64CC::ARM64_CC_AL | Arm64CC::ARM64_CC_NV)
        });
        let kind = if is_cond { InsnKind::CondJump } else { InsnKind::Jump };
        return ClassifiedInsn {
            kind,
            target_va: arm64_last_imm(detail),
            ..ClassifiedInsn::simple(kind)
        };
    }
    if id == Arm64Insn::ARM64_INS_CBZ as u32
        || id == Arm64Insn::ARM64_INS_CBNZ as u32
        || id == Arm64Insn::ARM64_INS_TBZ as u32
        || id == Arm64Insn::ARM64_INS_TBNZ as u32
    {
        return ClassifiedInsn {
            kind: InsnKind::CondJump,
            target_va: arm64_last_imm(detail),
            ..ClassifiedInsn::simple(InsnKind::CondJump)
        };
    }
    ClassifiedInsn::simple(InsnKind::Normal)
}

// ---------- ARM32 / Thumb ----------

fn arm32_is_predicated(detail: &InsnDetail<'_>) -> bool {
    detail.arch_detail().arm().is_some_and(|arm| {
        !matches!(arm.cc(), ArmCC::ARM_CC_INVALID | ArmCC::ARM_CC_AL)
    })
}

fn arm32_last_imm(detail: &InsnDetail<'_>) -> Option<u64> {
    let arch_detail = detail.arch_detail();
    let arm = arch_detail.arm()?;
    let mut last_imm = None;
    for op in arm.operands() {
        if let ArmOperandType::Imm(imm) = op.op_type {
            last_imm = Some((imm as u32) as u64);
        }
    }
    last_imm
}

fn arm32_operands_contain_reg(detail: &InsnDetail<'_>, target: u16, skip: usize) -> bool {
    let arch_detail = detail.arch_detail();
    let Some(arm) = arch_detail.arm() else {
        return false;
    };
    arm.operands()
        .skip(skip)
        .any(|op| matches!(op.op_type, ArmOperandType::Reg(RegId(r)) if r == target))
}

fn arm32_first_op_reg(detail: &InsnDetail<'_>) -> Option<u16> {
    let arch_detail = detail.arch_detail();
    let arm = arch_detail.arm()?;
    match arm.operands().next()?.op_type {
        ArmOperandType::Reg(RegId(r)) => Some(r),
        _ => None,
    }
}

fn arm32_ldr_pc_is_sp_pop(detail: &InsnDetail<'_>) -> bool {
    let arch_detail = detail.arch_detail();
    let Some(arm) = arch_detail.arm() else {
        return false;
    };
    let mut ops = arm.operands();
    let _dst = ops.next();
    let is_sp_mem = ops.next().is_some_and(|op| {
        matches!(
            op.op_type,
            ArmOperandType::Mem(mem) if mem.base().0 == ArmReg::ARM_REG_SP as u16 && mem.disp() == 0
        )
    });
    let is_post_four = ops
        .next()
        .is_some_and(|op| matches!(op.op_type, ArmOperandType::Imm(ARM32_SP_POP_IMM)));
    is_sp_mem && is_post_four
}

fn classify_arm32(insn: &Insn<'_>, detail: &InsnDetail<'_>, _mnemonic: &str) -> ClassifiedInsn {
    let id = insn.id().0;
    let predicated = arm32_is_predicated(detail);

    if id == ArmInsn::ARM_INS_SVC as u32 {
        return ClassifiedInsn::simple(InsnKind::Syscall);
    }
    if id == ArmInsn::ARM_INS_BKPT as u32
        || id == ArmInsn::ARM_INS_TRAP as u32
        || id == ArmInsn::ARM_INS_UDF as u32
    {
        return ClassifiedInsn::simple(InsnKind::Trap);
    }
    if id == ArmInsn::ARM_INS_BL as u32 || id == ArmInsn::ARM_INS_BLX as u32 {
        let tgt = arm32_last_imm(detail);
        return ClassifiedInsn {
            kind: InsnKind::Call,
            target_va: tgt,
            is_indirect: tgt.is_none(),
            ..ClassifiedInsn::simple(InsnKind::Call)
        };
    }
    if id == ArmInsn::ARM_INS_BX as u32 {
        let is_lr = arm32_first_op_reg(detail) == Some(ArmReg::ARM_REG_LR as u16);
        let kind = if is_lr {
            if predicated { InsnKind::CondRet } else { InsnKind::Ret }
        } else if predicated {
            InsnKind::CondJump
        } else {
            InsnKind::Jump
        };
        return ClassifiedInsn { kind, is_indirect: !is_lr, ..ClassifiedInsn::simple(kind) };
    }
    if id == ArmInsn::ARM_INS_B as u32 {
        let kind = if predicated { InsnKind::CondJump } else { InsnKind::Jump };
        return ClassifiedInsn {
            kind,
            target_va: arm32_last_imm(detail),
            ..ClassifiedInsn::simple(kind)
        };
    }
    if id == ArmInsn::ARM_INS_CBZ as u32 || id == ArmInsn::ARM_INS_CBNZ as u32 {
        return ClassifiedInsn {
            kind: InsnKind::CondJump,
            target_va: arm32_last_imm(detail),
            ..ClassifiedInsn::simple(InsnKind::CondJump)
        };
    }
    classify_arm32_pc_write(id, detail, predicated)
}

fn is_arm32_ldm(id: u32) -> bool {
    id == ArmInsn::ARM_INS_LDM as u32
        || id == ArmInsn::ARM_INS_LDMDA as u32
        || id == ArmInsn::ARM_INS_LDMDB as u32
        || id == ArmInsn::ARM_INS_LDMIB as u32
}

fn classify_arm32_pc_write(id: u32, detail: &InsnDetail<'_>, predicated: bool) -> ClassifiedInsn {
    let pc = ArmReg::ARM_REG_PC as u16;
    let is_pop_pc = id == ArmInsn::ARM_INS_POP as u32 && arm32_operands_contain_reg(detail, pc, 0);
    // For LDM*, operand 0 is the base address register; loaded registers begin at operand 1.
    let is_ldm_pc = is_arm32_ldm(id) && arm32_operands_contain_reg(detail, pc, 1);
    if is_pop_pc || is_ldm_pc {
        return ClassifiedInsn::simple(if predicated { InsnKind::CondRet } else { InsnKind::Ret });
    }
    if id == ArmInsn::ARM_INS_MOV as u32 && arm32_first_op_reg(detail) == Some(pc) {
        let is_lr = detail
            .arch_detail()
            .arm()
            .and_then(|a| a.operands().nth(1))
            .is_some_and(|op| matches!(op.op_type, ArmOperandType::Reg(RegId(r)) if r == ArmReg::ARM_REG_LR as u16));
        let kind = if is_lr {
            if predicated { InsnKind::CondRet } else { InsnKind::Ret }
        } else if predicated {
            InsnKind::CondJump
        } else {
            InsnKind::Jump
        };
        return ClassifiedInsn { kind, is_indirect: !is_lr, ..ClassifiedInsn::simple(kind) };
    }
    if id == ArmInsn::ARM_INS_LDR as u32 && arm32_first_op_reg(detail) == Some(pc) {
        if arm32_ldr_pc_is_sp_pop(detail) {
            return ClassifiedInsn::simple(if predicated { InsnKind::CondRet } else { InsnKind::Ret });
        }
        let kind = if predicated { InsnKind::CondJump } else { InsnKind::Jump };
        return ClassifiedInsn { kind, is_indirect: true, ..ClassifiedInsn::simple(kind) };
    }
    if id == ArmInsn::ARM_INS_TBB as u32 || id == ArmInsn::ARM_INS_TBH as u32 {
        let kind = if predicated { InsnKind::CondJump } else { InsnKind::Jump };
        return ClassifiedInsn { kind, is_indirect: true, ..ClassifiedInsn::simple(kind) };
    }
    ClassifiedInsn::simple(InsnKind::Normal)
}

// ---------- RISC-V 32/64 + RVC ----------

fn riscv_target_from_imm(arch: ArchKind, insn: &Insn<'_>, detail: &InsnDetail<'_>) -> Option<u64> {
    let arch_detail = detail.arch_detail();
    let rv = arch_detail.riscv()?;
    let mut last_imm: Option<i64> = None;
    for op in rv.operands() {
        if let RiscVOperand::Imm(imm) = op {
            last_imm = Some(imm);
        }
    }
    let imm = last_imm?;
    // Capstone v5 RISC-V stores signed PC-relative displacements in `op.imm`.
    let raw = insn.address().wrapping_add(imm as u64);
    Some(if arch == ArchKind::RiscV32 { raw & ADDR_MASK_32 } else { raw })
}

fn riscv_first_reg(detail: &InsnDetail<'_>) -> Option<u16> {
    let arch_detail = detail.arch_detail();
    let rv = arch_detail.riscv()?;
    match rv.operands().next()? {
        RiscVOperand::Reg(RegId(r)) => Some(r),
        _ => None,
    }
}

fn classify_riscv(
    arch: ArchKind,
    insn: &Insn<'_>,
    detail: &InsnDetail<'_>,
    mnemonic: &str,
) -> ClassifiedInsn {
    let id = insn.id().0;
    if id == RiscVInsn::RISCV_INS_ECALL as u32 {
        return ClassifiedInsn::simple(InsnKind::Syscall);
    }
    if id == RiscVInsn::RISCV_INS_EBREAK as u32 || id == RiscVInsn::RISCV_INS_C_EBREAK as u32 {
        return ClassifiedInsn::simple(InsnKind::Trap);
    }
    if mnemonic == "ret"
        || id == RiscVInsn::RISCV_INS_MRET as u32
        || id == RiscVInsn::RISCV_INS_SRET as u32
        || id == RiscVInsn::RISCV_INS_URET as u32
    {
        return ClassifiedInsn::simple(InsnKind::Ret);
    }
    if id == RiscVInsn::RISCV_INS_C_JR as u32 {
        let is_ra = riscv_first_reg(detail) == Some(RiscVReg::RISCV_REG_X1 as u16);
        let kind = if is_ra { InsnKind::Ret } else { InsnKind::Jump };
        return ClassifiedInsn { kind, is_indirect: !is_ra, ..ClassifiedInsn::simple(kind) };
    }
    if id == RiscVInsn::RISCV_INS_C_JALR as u32 {
        return ClassifiedInsn { kind: InsnKind::Call, is_indirect: true, ..ClassifiedInsn::simple(InsnKind::Call) };
    }
    if id == RiscVInsn::RISCV_INS_C_J as u32 || mnemonic == "j" {
        return ClassifiedInsn {
            kind: InsnKind::Jump,
            target_va: riscv_target_from_imm(arch, insn, detail),
            ..ClassifiedInsn::simple(InsnKind::Jump)
        };
    }
    if id == RiscVInsn::RISCV_INS_C_JAL as u32 {
        return ClassifiedInsn {
            kind: InsnKind::Call,
            target_va: riscv_target_from_imm(arch, insn, detail),
            ..ClassifiedInsn::simple(InsnKind::Call)
        };
    }
    classify_riscv_jal_and_branches(arch, id, insn, detail, mnemonic)
}

fn classify_riscv_jal_and_branches(
    arch: ArchKind,
    id: u32,
    insn: &Insn<'_>,
    detail: &InsnDetail<'_>,
    mnemonic: &str,
) -> ClassifiedInsn {
    if id == RiscVInsn::RISCV_INS_JAL as u32 {
        let rd_zero = riscv_first_reg(detail) == Some(RiscVReg::RISCV_REG_X0 as u16);
        let kind = if rd_zero { InsnKind::Jump } else { InsnKind::Call };
        return ClassifiedInsn {
            kind,
            target_va: riscv_target_from_imm(arch, insn, detail),
            ..ClassifiedInsn::simple(kind)
        };
    }
    if id == RiscVInsn::RISCV_INS_JALR as u32 {
        if mnemonic == "jr" || riscv_first_reg(detail) == Some(RiscVReg::RISCV_REG_X0 as u16) {
            return ClassifiedInsn { kind: InsnKind::Jump, is_indirect: true, ..ClassifiedInsn::simple(InsnKind::Jump) };
        }
        return ClassifiedInsn { kind: InsnKind::Call, is_indirect: true, ..ClassifiedInsn::simple(InsnKind::Call) };
    }
    if matches!(
        id,
        x if x == RiscVInsn::RISCV_INS_BEQ as u32
            || x == RiscVInsn::RISCV_INS_BNE as u32
            || x == RiscVInsn::RISCV_INS_BLT as u32
            || x == RiscVInsn::RISCV_INS_BGE as u32
            || x == RiscVInsn::RISCV_INS_BLTU as u32
            || x == RiscVInsn::RISCV_INS_BGEU as u32
            || x == RiscVInsn::RISCV_INS_C_BEQZ as u32
            || x == RiscVInsn::RISCV_INS_C_BNEZ as u32
    ) {
        return ClassifiedInsn {
            kind: InsnKind::CondJump,
            target_va: riscv_target_from_imm(arch, insn, detail),
            ..ClassifiedInsn::simple(InsnKind::CondJump)
        };
    }
    ClassifiedInsn::simple(InsnKind::Normal)
}

// ---------- MIPS 32/64 LE/BE ----------

fn mips_last_imm(detail: &InsnDetail<'_>) -> Option<i64> {
    let arch_detail = detail.arch_detail();
    let mips = arch_detail.mips()?;
    let mut last = None;
    for op in mips.operands() {
        if let MipsOperand::Imm(imm) = op {
            last = Some(imm);
        }
    }
    last
}

fn mips_operands(detail: &InsnDetail<'_>) -> Vec<MipsOperand> {
    detail
        .arch_detail()
        .mips()
        .map(|m| m.operands().collect())
        .unwrap_or_default()
}

fn mips_pseudo_direct_target(arch: ArchKind, insn: &Insn<'_>, imm: i64) -> u64 {
    let upper = insn.address().wrapping_add(MIPS_DELAY_SLOT_BYTES) & !MIPS_JUMP_LOW_MASK;
    let combined = upper | ((imm as u64) & MIPS_JUMP_LOW_MASK);
    if arch.is_mips32() {
        combined & ADDR_MASK_32
    } else {
        combined
    }
}

fn mips_branch_target(arch: ArchKind, imm: i64) -> u64 {
    if arch.is_mips32() {
        (imm as u64) & ADDR_MASK_32
    } else {
        imm as u64
    }
}

fn mips_delayed(kind: InsnKind, target_va: Option<u64>, is_indirect: bool) -> ClassifiedInsn {
    ClassifiedInsn {
        kind,
        target_va,
        mem_ref_va: None,
        is_indirect,
        has_delay_slot: true,
    }
}

fn classify_mips(
    arch: ArchKind,
    insn: &Insn<'_>,
    detail: &InsnDetail<'_>,
    mnemonic: &str,
) -> ClassifiedInsn {
    let id = insn.id().0;
    if id == MipsInsn::MIPS_INS_SYSCALL as u32 {
        return ClassifiedInsn::simple(InsnKind::Syscall);
    }
    if id == MipsInsn::MIPS_INS_ERET as u32 || id == MipsInsn::MIPS_INS_DERET as u32 {
        return ClassifiedInsn::simple(InsnKind::Ret);
    }
    if id == MipsInsn::MIPS_INS_BREAK as u32 {
        return ClassifiedInsn::simple(InsnKind::Trap);
    }
    if id == MipsInsn::MIPS_INS_TEQ as u32 {
        let ops = mips_operands(detail);
        let unconditional_trap = matches!(
            (ops.first(), ops.get(1)),
            (Some(MipsOperand::Reg(a)), Some(MipsOperand::Reg(b))) if a == b
        );
        return ClassifiedInsn::simple(if unconditional_trap { InsnKind::Trap } else { InsnKind::Normal });
    }
    if id == MipsInsn::MIPS_INS_JR as u32 || id == MipsInsn::MIPS_INS_JR_HB as u32 {
        let is_ra = mips_operands(detail)
            .first()
            .is_some_and(|op| matches!(op, MipsOperand::Reg(RegId(r)) if *r == MipsReg::MIPS_REG_RA as u16));
        return mips_delayed(if is_ra { InsnKind::Ret } else { InsnKind::Jump }, None, !is_ra);
    }
    if id == MipsInsn::MIPS_INS_JALR as u32 || id == MipsInsn::MIPS_INS_JALR_HB as u32 {
        let ops = mips_operands(detail);
        let rd_zero = matches!(ops.first(), Some(MipsOperand::Reg(RegId(r))) if *r == MipsReg::MIPS_REG_ZERO as u16);
        let rs_ra = matches!(ops.get(1), Some(MipsOperand::Reg(RegId(r))) if *r == MipsReg::MIPS_REG_RA as u16);
        if rd_zero && rs_ra {
            return mips_delayed(InsnKind::Ret, None, false);
        }
        return mips_delayed(if rd_zero { InsnKind::Jump } else { InsnKind::Call }, None, true);
    }
    classify_mips_jumps_and_branches(arch, id, insn, detail, mnemonic)
}

fn classify_mips_jumps_and_branches(
    arch: ArchKind,
    id: u32,
    insn: &Insn<'_>,
    detail: &InsnDetail<'_>,
    mnemonic: &str,
) -> ClassifiedInsn {
    if id == MipsInsn::MIPS_INS_J as u32 {
        let tgt = mips_last_imm(detail).map(|imm| mips_pseudo_direct_target(arch, insn, imm));
        return mips_delayed(InsnKind::Jump, tgt, false);
    }
    if id == MipsInsn::MIPS_INS_JAL as u32 || id == MipsInsn::MIPS_INS_JALX as u32 {
        let tgt = mips_last_imm(detail).map(|imm| mips_pseudo_direct_target(arch, insn, imm));
        return mips_delayed(InsnKind::Call, tgt, false);
    }
    if id == MipsInsn::MIPS_INS_BAL as u32
        || id == MipsInsn::MIPS_INS_BGEZAL as u32
        || id == MipsInsn::MIPS_INS_BLTZAL as u32
        || id == MipsInsn::MIPS_INS_BGEZALL as u32
        || id == MipsInsn::MIPS_INS_BLTZALL as u32
    {
        let tgt = mips_last_imm(detail).map(|imm| mips_branch_target(arch, imm));
        return mips_delayed(InsnKind::Call, tgt, false);
    }
    if id == MipsInsn::MIPS_INS_B as u32 || mnemonic == "b" {
        let tgt = mips_last_imm(detail).map(|imm| mips_branch_target(arch, imm));
        return mips_delayed(InsnKind::Jump, tgt, false);
    }
    classify_mips_cond_branches(arch, id, detail)
}

fn classify_mips_cond_branches(arch: ArchKind, id: u32, detail: &InsnDetail<'_>) -> ClassifiedInsn {
    let is_beq = id == MipsInsn::MIPS_INS_BEQ as u32 || id == MipsInsn::MIPS_INS_BEQL as u32;
    let is_bgez = id == MipsInsn::MIPS_INS_BGEZ as u32 || id == MipsInsn::MIPS_INS_BGEZL as u32;
    if is_beq || is_bgez {
        let ops = mips_operands(detail);
        let unconditional = if is_beq {
            matches!((ops.first(), ops.get(1)), (Some(MipsOperand::Reg(a)), Some(MipsOperand::Reg(b))) if a == b)
        } else {
            matches!(ops.first(), Some(MipsOperand::Reg(RegId(r))) if *r == MipsReg::MIPS_REG_ZERO as u16)
        };
        let tgt = mips_last_imm(detail).map(|imm| mips_branch_target(arch, imm));
        return mips_delayed(if unconditional { InsnKind::Jump } else { InsnKind::CondJump }, tgt, false);
    }
    let is_cond = matches!(
        id,
        x if x == MipsInsn::MIPS_INS_BNE as u32
            || x == MipsInsn::MIPS_INS_BNEL as u32
            || x == MipsInsn::MIPS_INS_BGTZ as u32
            || x == MipsInsn::MIPS_INS_BGTZL as u32
            || x == MipsInsn::MIPS_INS_BLEZ as u32
            || x == MipsInsn::MIPS_INS_BLEZL as u32
            || x == MipsInsn::MIPS_INS_BLTZ as u32
            || x == MipsInsn::MIPS_INS_BLTZL as u32
            || x == MipsInsn::MIPS_INS_BEQZ as u32
            || x == MipsInsn::MIPS_INS_BNEZ as u32
            || x == MipsInsn::MIPS_INS_BC1F as u32
            || x == MipsInsn::MIPS_INS_BC1FL as u32
            || x == MipsInsn::MIPS_INS_BC1T as u32
            || x == MipsInsn::MIPS_INS_BC1TL as u32
    );
    if is_cond {
        let tgt = mips_last_imm(detail).map(|imm| mips_branch_target(arch, imm));
        return mips_delayed(InsnKind::CondJump, tgt, false);
    }
    ClassifiedInsn::simple(InsnKind::Normal)
}
