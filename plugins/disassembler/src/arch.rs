//! Multi-architecture definitions, Capstone 0.14 engine construction, and bounded raw-code
//! prologue heuristics.

use capstone::arch::arm::ArchMode as ArmMode;
use capstone::arch::arm64::ArchMode as Arm64Mode;
use capstone::arch::mips::ArchMode as MipsMode;
use capstone::arch::riscv::{ArchExtraMode as RiscVExtraMode, ArchMode as RiscVMode};
use capstone::arch::x86::{ArchMode as X86Mode, ArchSyntax as X86Syntax};
use capstone::prelude::*;
use capstone::{Capstone, Endian};

const ALIGN_X86: usize = 1;
const ALIGN_HALFWORD: usize = 2;
const ALIGN_WORD: usize = 4;

const MAX_INSN_BYTES_X86: usize = 15;
const MAX_INSN_BYTES_WORD: usize = 4;

const BITS_16: u8 = 16;
const BITS_32: u8 = 32;
const BITS_64: u8 = 64;

const PROLOGUE_GUESS_SCAN_BYTES: usize = 4096;
const PROLOGUE_GUESS_MIN_SCORE: usize = 2;
const PROLOGUE_HEAD_BONUS: usize = 2;
const HALFWORD_BYTES: usize = 2;
const WORD_BYTES: usize = 4;

pub const X86_64_ENDBR64: [u8; 4] = [0xF3, 0x0F, 0x1E, 0xFA];
pub const X86_64_PUSH_RBP_MOV_RSP: [u8; 4] = [0x55, 0x48, 0x89, 0xE5];
pub const X86_64_PUSH_RBP_MOV_RSP_ALT: [u8; 4] = [0x55, 0x48, 0x8B, 0xEC];
pub const X86_64_PUSH_RBP_SUB_RSP_PREFIX: [u8; 4] = [0x55, 0x48, 0x83, 0xEC];
pub const X86_64_PUSH_RBP_SUB_RSP_LEN: usize = 5;
pub const X86_64_SUB_RSP_IMM8_IDX: usize = 4;
pub const X86_64_SUB_RSP_MAX_POS_IMM8: u8 = 0x7F;

pub const X86_32_ENDBR32: [u8; 4] = [0xF3, 0x0F, 0x1E, 0xFB];
pub const X86_32_PUSH_EBP_MOV_ESP: [u8; 3] = [0x55, 0x89, 0xE5];
pub const X86_32_PUSH_EBP_MOV_ESP_ALT: [u8; 3] = [0x55, 0x8B, 0xEC];

pub const ARM64_STP_FP_LR_MASK: u32 = 0xFFC0_7FFF;
pub const ARM64_STP_FP_LR_PRE: u32 = 0xA980_7BFD;
pub const ARM64_STP_FP_LR_OFF: u32 = 0xA900_7BFD;
pub const ARM64_PACIASP: u32 = 0xD503_233F;
pub const ARM64_PACIBSP: u32 = 0xD503_237F;
pub const ARM64_RET: u32 = 0xD65F_03C0;

// Enforce PC=0 (bit 15), LR=1 (bit 14), SP=0 (bit 13); allow r12/ip (bit 12) and r0..r11.
pub const ARM32_PUSH_LR_MASK: u32 = 0xFFFF_E000;
pub const ARM32_PUSH_LR_VAL: u32 = 0xE92D_4000;
pub const ARM32_BX_LR: u32 = 0xE12F_FF1E;

pub const THUMB_PUSH_LR_MASK: u16 = 0xFF00;
pub const THUMB_PUSH_LR_VAL: u16 = 0xB500;
pub const THUMB32_PUSH_W_HW1: u16 = 0xE92D;
pub const THUMB32_PUSH_W_MASK: u16 = 0xE000;
pub const THUMB32_PUSH_W_LR_VAL: u16 = 0x4000;

pub const RISCV_ADDI_SP_NEG_MASK: u32 = 0x800F_FFFF;
pub const RISCV_ADDI_SP_NEG_VAL: u32 = 0x8001_0113;
pub const RISCV_RET_INSN: u32 = 0x0000_8067;
pub const RVC_ADDI16SP_NEG_MASK: u16 = 0xFF83;
pub const RVC_ADDI16SP_NEG_VAL: u16 = 0x7101;
pub const RVC_JR_RA: u16 = 0x8082;

pub const MIPS_ADDIU_SP_NEG_MASK: u32 = 0xFFFF_8000;
pub const MIPS_ADDIU_SP_NEG_VAL: u32 = 0x27BD_8000;
pub const MIPS64_DADDIU_SP_NEG_VAL: u32 = 0x67BD_8000;
pub const MIPS_JR_RA: u32 = 0x03E0_0008;

/// Supported disassembly architectures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchKind {
    X86_64,
    X86,
    X86_16,
    Arm64,
    Arm,
    Thumb,
    RiscV64,
    RiscV32,
    Mips32,
    Mips32Be,
    Mips64,
    Mips64Be,
}

impl ArchKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "x86_64" | "x86-64" | "amd64" | "x64" => Some(Self::X86_64),
            "x86" | "i386" | "i686" | "x86_32" | "x86-32" => Some(Self::X86),
            "x86_16" | "x86-16" | "i8086" | "real16" => Some(Self::X86_16),
            "arm64" | "aarch64" => Some(Self::Arm64),
            "arm" | "arm32" => Some(Self::Arm),
            "thumb" | "thumb2" => Some(Self::Thumb),
            "riscv64" | "rv64" | "riscv64gc" => Some(Self::RiscV64),
            "riscv32" | "rv32" | "riscv32gc" => Some(Self::RiscV32),
            "mips32" | "mips" | "mipsel" | "mips32el" => Some(Self::Mips32),
            "mips32be" | "mipsbe" => Some(Self::Mips32Be),
            "mips64" | "mips64el" => Some(Self::Mips64),
            "mips64be" => Some(Self::Mips64Be),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::X86 => "x86",
            Self::X86_16 => "x86_16",
            Self::Arm64 => "arm64",
            Self::Arm => "arm",
            Self::Thumb => "thumb",
            Self::RiscV64 => "riscv64",
            Self::RiscV32 => "riscv32",
            Self::Mips32 => "mips32",
            Self::Mips32Be => "mips32be",
            Self::Mips64 => "mips64",
            Self::Mips64Be => "mips64be",
        }
    }

    pub const fn insn_align(self) -> usize {
        match self {
            Self::X86_64 | Self::X86 | Self::X86_16 => ALIGN_X86,
            Self::Thumb | Self::RiscV64 | Self::RiscV32 => ALIGN_HALFWORD,
            Self::Arm64 | Self::Arm | Self::Mips32 | Self::Mips32Be | Self::Mips64 | Self::Mips64Be => {
                ALIGN_WORD
            }
        }
    }

    pub const fn max_insn_bytes(self) -> usize {
        match self {
            Self::X86_64 | Self::X86 | Self::X86_16 => MAX_INSN_BYTES_X86,
            _ => MAX_INSN_BYTES_WORD,
        }
    }

    pub const fn is_x86(self) -> bool {
        matches!(self, Self::X86_64 | Self::X86 | Self::X86_16)
    }

    pub const fn is_mips(self) -> bool {
        matches!(self, Self::Mips32 | Self::Mips32Be | Self::Mips64 | Self::Mips64Be)
    }

    pub const fn is_mips32(self) -> bool {
        matches!(self, Self::Mips32 | Self::Mips32Be)
    }

    pub const fn is_thumb(self) -> bool {
        matches!(self, Self::Thumb)
    }

    pub const fn is_arm32_or_thumb(self) -> bool {
        matches!(self, Self::Arm | Self::Thumb)
    }

    pub const fn is_riscv(self) -> bool {
        matches!(self, Self::RiscV64 | Self::RiscV32)
    }

    pub const fn bits(self) -> u8 {
        match self {
            Self::X86_16 => BITS_16,
            Self::X86 | Self::Arm | Self::Thumb | Self::RiscV32 | Self::Mips32 | Self::Mips32Be => {
                BITS_32
            }
            Self::X86_64 | Self::Arm64 | Self::RiscV64 | Self::Mips64 | Self::Mips64Be => BITS_64,
        }
    }

    pub const fn endian_str(self) -> &'static str {
        match self {
            Self::Mips32Be | Self::Mips64Be => "big",
            _ => "little",
        }
    }
}

/// Disassembly syntax selection (x86-family only; non-x86 always uses `Default`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxKind {
    Default,
    Intel,
    Att,
}

impl SyntaxKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Intel => "intel",
            Self::Att => "att",
        }
    }

    pub fn resolve(arch: ArchKind, explicit: Option<&str>) -> Result<Self, String> {
        if arch.is_x86() {
            return match explicit.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                None | Some("intel") => Ok(Self::Intel),
                Some("att") => Ok(Self::Att),
                Some(other) => Err(format!(
                    "unsupported syntax '{}': expected 'intel' or 'att'",
                    other
                )),
            };
        }
        match explicit {
            None => Ok(Self::Default),
            Some(other) => Err(format!(
                "syntax '{}' is only supported for x86 architectures, not '{}'",
                other,
                arch.as_str()
            )),
        }
    }
}

/// Builds a fresh, isolated `Capstone` engine instance (`skipdata` always OFF).
pub fn build_capstone(
    arch: ArchKind,
    syntax: SyntaxKind,
    detail: bool,
) -> Result<Capstone, String> {
    let cs = match arch {
        ArchKind::X86_64 | ArchKind::X86 | ArchKind::X86_16 => {
            build_x86_capstone(arch, syntax, detail)
        }
        ArchKind::Arm64 => Capstone::new()
            .arm64()
            .mode(Arm64Mode::Arm)
            .detail(detail)
            .build(),
        ArchKind::Arm | ArchKind::Thumb => build_arm_capstone(arch, detail),
        ArchKind::RiscV64 | ArchKind::RiscV32 => build_riscv_capstone(arch, detail),
        ArchKind::Mips32 | ArchKind::Mips32Be | ArchKind::Mips64 | ArchKind::Mips64Be => {
            build_mips_capstone(arch, detail)
        }
    };
    cs.map_err(|e| format!("failed to initialize Capstone for '{}': {}", arch.as_str(), e))
}

fn build_x86_capstone(
    arch: ArchKind,
    syntax: SyntaxKind,
    detail: bool,
) -> capstone::CsResult<Capstone> {
    let mode = match arch {
        ArchKind::X86_64 => X86Mode::Mode64,
        ArchKind::X86 => X86Mode::Mode32,
        _ => X86Mode::Mode16,
    };
    let syn = match syntax {
        SyntaxKind::Att => X86Syntax::Att,
        SyntaxKind::Intel | SyntaxKind::Default => X86Syntax::Intel,
    };
    Capstone::new()
        .x86()
        .mode(mode)
        .syntax(syn)
        .detail(detail)
        .build()
}

fn build_arm_capstone(arch: ArchKind, detail: bool) -> capstone::CsResult<Capstone> {
    let mode = if arch == ArchKind::Thumb {
        ArmMode::Thumb
    } else {
        ArmMode::Arm
    };
    Capstone::new()
        .arm()
        .mode(mode)
        .endian(Endian::Little)
        .detail(detail)
        .build()
}

fn build_riscv_capstone(arch: ArchKind, detail: bool) -> capstone::CsResult<Capstone> {
    let mode = if arch == ArchKind::RiscV64 {
        RiscVMode::RiscV64
    } else {
        RiscVMode::RiscV32
    };
    Capstone::new()
        .riscv()
        .mode(mode)
        .extra_mode([RiscVExtraMode::RiscVC].into_iter())
        .detail(detail)
        .build()
}

fn build_mips_capstone(arch: ArchKind, detail: bool) -> capstone::CsResult<Capstone> {
    let (mode, endian) = match arch {
        ArchKind::Mips32 => (MipsMode::Mips32, Endian::Little),
        ArchKind::Mips32Be => (MipsMode::Mips32, Endian::Big),
        ArchKind::Mips64 => (MipsMode::Mips64, Endian::Little),
        _ => (MipsMode::Mips64, Endian::Big),
    };
    Capstone::new()
        .mips()
        .mode(mode)
        .endian(endian)
        .detail(detail)
        .build()
}

fn read_halfword(slice: &[u8], off: usize) -> Option<u16> {
    let chunk: [u8; HALFWORD_BYTES] = slice
        .get(off..off.checked_add(HALFWORD_BYTES)?)?
        .try_into()
        .ok()?;
    Some(u16::from_le_bytes(chunk))
}

fn read_word(slice: &[u8], off: usize, le: bool) -> Option<u32> {
    let chunk: [u8; WORD_BYTES] = slice.get(off..off.checked_add(WORD_BYTES)?)?.try_into().ok()?;
    Some(if le { u32::from_le_bytes(chunk) } else { u32::from_be_bytes(chunk) })
}

/// Bounded heuristic sniffer for raw shellcode / non-zero code slices when `arch == "auto"`.
pub fn guess_arch_from_prologues(bytes: &[u8]) -> Option<ArchKind> {
    let scan = &bytes[..bytes.len().min(PROLOGUE_GUESS_SCAN_BYTES)];
    if scan.len() < HALFWORD_BYTES {
        return None;
    }

    let mut scores = [
        (ArchKind::X86_64, score_x86_64(scan)),
        (ArchKind::X86, score_x86_32(scan)),
        (ArchKind::Arm64, score_arm64(scan)),
        (ArchKind::Arm, score_arm32(scan)),
        (ArchKind::Thumb, score_thumb(scan)),
        (ArchKind::RiscV64, score_riscv(scan)),
        (ArchKind::Mips32Be, score_mips(scan, false)),
        (ArchKind::Mips32, score_mips(scan, true)),
    ];
    scores.sort_by_key(|a| std::cmp::Reverse(a.1));
    let (best_arch, best_score) = scores[0];
    let second_score = scores[1].1;
    if best_score >= PROLOGUE_GUESS_MIN_SCORE && best_score > second_score {
        Some(best_arch)
    } else {
        None
    }
}

fn score_x86_64(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while i + WORD_BYTES <= scan.len() {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        let w = &scan[i..i + WORD_BYTES];
        if w == X86_64_ENDBR64 || w == X86_64_PUSH_RBP_MOV_RSP || w == X86_64_PUSH_RBP_MOV_RSP_ALT {
            score = score.saturating_add(bonus);
            i += WORD_BYTES;
        } else {
            i += 1;
        }
    }
    score
}

fn score_x86_32(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let pat_len = X86_32_PUSH_EBP_MOV_ESP.len();
    let mut i = 0usize;
    while i + pat_len <= scan.len() {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        if scan[i..].starts_with(&X86_32_ENDBR32) {
            score = score.saturating_add(bonus);
            i += WORD_BYTES;
        } else {
            let w = &scan[i..i + pat_len];
            if w == X86_32_PUSH_EBP_MOV_ESP || w == X86_32_PUSH_EBP_MOV_ESP_ALT {
                score = score.saturating_add(bonus);
                i += pat_len;
            } else {
                i += 1;
            }
        }
    }
    score
}

fn score_arm64(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while let Some(word) = read_word(scan, i, true) {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        let masked = word & ARM64_STP_FP_LR_MASK;
        let is_stp = masked == ARM64_STP_FP_LR_PRE || masked == ARM64_STP_FP_LR_OFF;
        let is_pac = word == ARM64_PACIASP || word == ARM64_PACIBSP;
        if is_stp || is_pac || word == ARM64_RET {
            score = score.saturating_add(bonus);
        }
        i += WORD_BYTES;
    }
    score
}

fn score_arm32(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while let Some(word) = read_word(scan, i, true) {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        if (word & ARM32_PUSH_LR_MASK) == ARM32_PUSH_LR_VAL || word == ARM32_BX_LR {
            score = score.saturating_add(bonus);
        }
        i += WORD_BYTES;
    }
    score
}

fn score_thumb(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while let Some(hw) = read_halfword(scan, i) {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        if (hw & THUMB_PUSH_LR_MASK) == THUMB_PUSH_LR_VAL {
            score = score.saturating_add(bonus);
        } else if hw == THUMB32_PUSH_W_HW1
            && let Some(hw2) = read_halfword(scan, i + HALFWORD_BYTES)
            && (hw2 & THUMB32_PUSH_W_MASK) == THUMB32_PUSH_W_LR_VAL
        {
            score = score.saturating_add(bonus);
            i += HALFWORD_BYTES;
        }
        i += HALFWORD_BYTES;
    }
    score
}

fn score_riscv(scan: &[u8]) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while let Some(hw) = read_halfword(scan, i) {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        let rvc_hit = (hw & RVC_ADDI16SP_NEG_MASK) == RVC_ADDI16SP_NEG_VAL || hw == RVC_JR_RA;
        let rv32_hit = read_word(scan, i, true).is_some_and(|w| {
            (w & RISCV_ADDI_SP_NEG_MASK) == RISCV_ADDI_SP_NEG_VAL || w == RISCV_RET_INSN
        });
        if rvc_hit || rv32_hit {
            score = score.saturating_add(bonus);
        }
        i += ALIGN_HALFWORD;
    }
    score
}

fn score_mips(scan: &[u8], le: bool) -> usize {
    let mut score = 0usize;
    let mut i = 0usize;
    while let Some(word) = read_word(scan, i, le) {
        let bonus = if i == 0 { PROLOGUE_HEAD_BONUS } else { 1 };
        let masked = word & MIPS_ADDIU_SP_NEG_MASK;
        if masked == MIPS_ADDIU_SP_NEG_VAL || masked == MIPS64_DADDIU_SP_NEG_VAL || word == MIPS_JR_RA
        {
            score = score.saturating_add(bonus);
        }
        i += WORD_BYTES;
    }
    score
}
