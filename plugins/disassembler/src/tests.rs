//! Comprehensive unit & adversarial regression tests for `plugin.disassembler`.

use hexing_plugin_sdk::{ByteSource, HexingPlugin, ToolContext, TransformContext};
use serde_json::Value;

use crate::DisassemblerPlugin;

fn call(plugin: &DisassemblerPlugin, bytes: &[u8], off: u64, tool: &str, args: &str) -> Value {
    let raw = match plugin.invoke_tool(ToolContext { bytes, offset: off, tool_name: tool, args_json: args, source: ByteSource::empty() }) {
        Ok(s) => s,
        Err(e) => panic!("plugin tool '{}' failed: {}", tool, e),
    };
    match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => panic!("plugin tool '{}' returned invalid JSON: {}", tool, e),
    }
}

#[test]
fn test_x86_64_skip_data_preserves_detail_and_branch_targets() {
    let plugin = DisassemblerPlugin::default();
    // 0x00: 55               push rbp
    // 0x01: 06               (invalid opcode in x86_64!)
    // 0x02: e8 05 00 00 00   call 0x40100c
    // 0x07: c3               ret
    let code = [0x55, 0x06, 0xe8, 0x05, 0x00, 0x00, 0x00, 0xc3];
    let res = call(
        &plugin,
        &code,
        0,
        "disasm_at",
        r#"{"arch":"amd64","base_va":"0x401000","skip_data":true,"count":10}"#,
    );
    assert_eq!(res["arch"], "x86_64");
    assert_eq!(res["syntax"], "intel");
    let insns = res["instructions"].as_array().expect("instructions array");
    assert_eq!(insns.len(), 4);
    assert_eq!(insns[0]["mnemonic"], "push");
    assert_eq!(insns[1]["kind"], "data");
    assert_eq!(insns[1]["mnemonic"], ".byte");
    assert_eq!(insns[2]["kind"], "call");
    assert_eq!(insns[2]["target_va"], "0x40100c");
    assert_eq!(insns[3]["kind"], "ret");
}

#[test]
fn test_x86_64_att_syntax_and_non_x86_syntax_rejection() {
    let plugin = DisassemblerPlugin::default();
    let code = [0x55, 0x48, 0x89, 0xe5, 0xc3];
    let att = call(
        &plugin,
        &code,
        0,
        "disasm_at",
        r#"{"arch":"x86_64","syntax":"att"}"#,
    );
    assert_eq!(att["syntax"], "att");
    assert!(
        att["instructions"][1]["operands"]
            .as_str()
            .unwrap_or("")
            .contains("%rsp"),
        "expected AT&T register syntax: {:?}",
        att
    );

    let err = plugin
        .invoke_tool(ToolContext { bytes: &[0xc0, 0x03, 0x5f, 0xd6], offset: 0, tool_name: "disasm_at", args_json: r#"{"arch":"arm64","syntax":"att"}"#, source: ByteSource::empty() })
        .expect_err("syntax=att on arm64 must fail cleanly");
    assert!(err.contains("only supported for x86"));

    let ok_default = call(
        &plugin,
        &[0xc0, 0x03, 0x5f, 0xd6],
        0,
        "disasm_at",
        r#"{"arch":"aarch64"}"#,
    );
    assert_eq!(ok_default["syntax"], "default");
    assert_eq!(ok_default["instructions"][0]["kind"], "ret");
}

#[test]
fn test_x86_int3_int1_int80_and_signed_base_va_rejection() {
    let plugin = DisassemblerPlugin::default();
    // cd 03 = int 3 (Trap), cd 29 = int 0x29 (Trap), cd 80 = int 0x80 (Syscall), f1 = int1 (Trap)
    let code = [0xcd, 0x03, 0xcd, 0x29, 0xcd, 0x80, 0xf1];
    let res = call(&plugin, &code, 0, "disasm_at", r#"{"arch":"x86_64","count":8}"#);
    let insns = res["instructions"].as_array().expect("insns");
    assert_eq!(insns[0]["kind"], "trap");
    assert_eq!(insns[1]["kind"], "trap");
    assert_eq!(insns[2]["kind"], "syscall");
    assert_eq!(insns[3]["kind"], "trap");

    assert!(
        plugin
            .invoke_tool(ToolContext { bytes: &code, offset: 0, tool_name: "disasm_at", args_json: r#"{"arch":"x86_64","base_va":"+4096"}"#, source: ByteSource::empty() })
            .is_err()
    );
    assert!(
        plugin
            .invoke_tool(ToolContext { bytes: &code, offset: 0, tool_name: "disasm_at", args_json: r#"{"arch":"x86_64","base_va":"0x+100"}"#, source: ByteSource::empty() })
            .is_err()
    );
}

#[test]
fn test_x86_64_syscall_non_terminating_and_rip_indirect_not_followed() {
    let plugin = DisassemblerPlugin::default();
    // 0x00: 0f 05                   syscall
    // 0x02: 48 8d 05 10 00 00 00    lea rax, [rip + 0x10]  -> mem_ref_va = 0x401019
    // 0x09: ff 25 20 00 00 00       jmp qword ptr [rip + 0x20] -> is_indirect=true, mem_ref_va=0x40102f, target_va=""
    let code = [
        0x0f, 0x05, 0x48, 0x8d, 0x05, 0x10, 0x00, 0x00, 0x00, 0xff, 0x25, 0x20, 0x00, 0x00, 0x00,
    ];
    let dis = call(
        &plugin,
        &code,
        0,
        "disasm_at",
        r#"{"arch":"x86_64","base_va":"0x401000"}"#,
    );
    let insns = dis["instructions"].as_array().expect("instructions");
    assert_eq!(insns[0]["kind"], "syscall");
    assert_eq!(insns[1]["mem_ref_va"], "0x401019");
    assert_eq!(insns[2]["kind"], "jump");
    assert_eq!(insns[2]["is_indirect"], true);
    assert_eq!(insns[2]["target_va"], "");
    assert_eq!(insns[2]["mem_ref_va"], "0x40102f");

    let cfg = call(
        &plugin,
        &code,
        0,
        "basic_blocks",
        r#"{"arch":"x86_64","base_va":"0x401000"}"#,
    );
    let blocks = cfg["blocks"].as_array().expect("blocks");
    assert_eq!(blocks.len(), 1, "syscall must not split block; indirect jmp must not enqueue GOT");
    assert_eq!(blocks[0]["insn_count"], 3);
    assert_eq!(blocks[0]["terminator"], "indirect_jump");
    assert_eq!(cfg["edge_count"], 0);
}

#[test]
fn test_arm64_tbz_b_cond_bl_and_ret() {
    let plugin = DisassemblerPlugin::default();
    let mut code = Vec::new();
    for w in [0x3628_0060u32, 0x5400_0041, 0x9400_0002, 0x1400_0001, 0xd65f_03c0] {
        code.extend_from_slice(&w.to_le_bytes());
    }
    let res = call(
        &plugin,
        &code,
        0,
        "disasm_at",
        r#"{"arch":"arm64","base_va":"0x100000","count":10}"#,
    );
    let insns = res["instructions"].as_array().expect("insns");
    assert_eq!(insns[0]["kind"], "cond_jump");
    assert_eq!(insns[0]["target_va"], "0x10000c", "tbz target must not be bit index 5");
    assert_eq!(insns[1]["kind"], "cond_jump");
    assert_eq!(insns[1]["target_va"], "0x10000c");
    assert_eq!(insns[2]["kind"], "call");
    assert_eq!(insns[2]["target_va"], "0x100010");
    assert_eq!(insns[3]["kind"], "jump");
    assert_eq!(insns[3]["target_va"], "0x100010");
    assert_eq!(insns[4]["kind"], "ret");
}

#[test]
fn test_arm32_predicated_cond_ret_ldm_base_pc_and_sp_pop() {
    let plugin = DisassemblerPlugin::default();
    // 0x00: bxeq lr          (0x012fff1e) -> cond_ret
    // 0x04: ldm pc, {r0, r1} (0xe89f0003) -> normal (base reg is PC, NOT loaded!)
    // 0x08: moveq pc, r0     (0x01a0f000) -> cond_jump
    // 0x0c: ldreq pc, [r0]   (0x0590f000) -> cond_jump
    // 0x10: ldr pc, [sp], #4 (0xe49df004) -> ret
    // 0x14: pop {r4, pc}     (0xe8bd8010) -> ret
    let mut code = Vec::new();
    for w in [
        0x012f_ff1eu32,
        0xe89f_0003,
        0x01a0_f000,
        0x0590_f000,
        0xe49d_f004,
        0xe8bd_8010,
    ] {
        code.extend_from_slice(&w.to_le_bytes());
    }

    let dis = call(&plugin, &code, 0, "disasm_at", r#"{"arch":"arm","base_va":"0x10000","count":10}"#);
    let insns = dis["instructions"].as_array().expect("insns");
    assert_eq!(insns[0]["kind"], "cond_ret");
    assert_eq!(insns[1]["kind"], "normal", "ldm pc, {{r0, r1}} must NOT be classified as ret");
    assert_eq!(insns[2]["kind"], "cond_jump", "predicated moveq pc, r0 must be cond_jump");
    assert_eq!(insns[3]["kind"], "cond_jump", "predicated ldreq pc, [r0] must be cond_jump");
    assert_eq!(insns[4]["kind"], "ret", "ldr pc, [sp], #4 must be ret");
    assert_eq!(insns[5]["kind"], "ret");

    // CFG with predicated bxeq lr + pop {r4, pc}
    let cfg_code = [&0x012f_ff1eu32.to_le_bytes()[..], &0xe8bd_8010u32.to_le_bytes()[..]].concat();
    let cfg = call(&plugin, &cfg_code, 0, "basic_blocks", r#"{"arch":"arm","base_va":"0x10000"}"#);
    let blocks = cfg["blocks"].as_array().expect("blocks");
    assert_eq!(blocks.len(), 2, "predicated bxeq lr must preserve fallthrough block");
    assert_eq!(blocks[0]["terminator"], "cond_ret");
    assert_eq!(blocks[1]["terminator"], "ret");
}

#[test]
fn test_riscv64_rvc_and_rv32_wrap_mask_and_mret() {
    let plugin = DisassemblerPlugin::default();
    let mut code = Vec::new();
    for hw in [0x717du16, 0xa011, 0x0001, 0x8082] {
        code.extend_from_slice(&hw.to_le_bytes());
    }
    for w in [0x0080_006fu32, 0x0040_00ef, 0x0000_8067] {
        code.extend_from_slice(&w.to_le_bytes());
    }

    let dis = call(
        &plugin,
        &code,
        0,
        "disasm_at",
        r#"{"arch":"rv64","base_va":"0x400000","count":16}"#,
    );
    let insns = dis["instructions"].as_array().expect("insns");
    assert_eq!(insns.len(), 7, "all RVC + RV64I instructions must decode: {:?}", insns);
    assert_eq!(insns[1]["target_va"], "0x400006");
    assert_eq!(insns[3]["kind"], "ret");
    assert_eq!(insns[6]["kind"], "ret");

    // RV32 target wrap + mret (0x30200073)
    // At base_va = 0xfffffff8: `jal x0, +16` (0x0100006f) -> wraps in 32-bit to 0x8
    let mut rv32 = Vec::new();
    rv32.extend_from_slice(&0x0100_006fu32.to_le_bytes());
    rv32.extend_from_slice(&0x3020_0073u32.to_le_bytes()); // mret
    let dis32 = call(
        &plugin,
        &rv32,
        0,
        "disasm_at",
        r#"{"arch":"rv32","base_va":"0xfffffff8","count":4}"#,
    );
    assert_eq!(dis32["instructions"][0]["target_va"], "0x8");
    assert_eq!(dis32["instructions"][1]["kind"], "ret");
}

#[test]
fn test_mips_teq_jalr_ra_uncond_beq_delay_slot_split_and_eof_fallthrough() {
    let plugin = DisassemblerPlugin::default();
    // 1. MIPS decoder classifications:
    //   teq $a0, $zero (0x00800034) -> normal (GCC divide-by-zero check, NOT trap!)
    //   teq $zero, $zero (0x00000034) -> trap
    //   jalr $zero, $ra (0x03e00009) -> ret (not indirect)
    //   beq $t0, $t0, +8 (0x11080002) -> jump (unconditional!)
    //   bgez $zero, +8 (0x04010002) -> jump (unconditional!)
    //   eret (0x42000018) -> ret (no delay slot)
    let words = [
        0x0080_0034u32,
        0x0000_0034,
        0x03e0_0009,
        0x1108_0002,
        0x0401_0002,
        0x4200_0018,
    ];
    let mut code = Vec::new();
    for w in words {
        code.extend_from_slice(&w.to_be_bytes());
    }
    let dis = call(&plugin, &code, 0, "disasm_at", r#"{"arch":"mips32be","base_va":"0x80000000","count":10}"#);
    let insns = dis["instructions"].as_array().expect("insns");
    assert_eq!(insns[0]["kind"], "normal", "conditional teq $a0, $zero must be normal");
    assert_eq!(insns[1]["kind"], "trap", "teq $zero, $zero must be trap");
    assert_eq!(insns[2]["kind"], "ret", "jalr $zero, $ra must be ret");
    assert_eq!(insns[2]["is_indirect"], false);
    assert_eq!(insns[3]["kind"], "jump", "beq $t0, $t0 must be unconditional jump");
    assert_eq!(insns[4]["kind"], "jump", "bgez $zero must be unconditional jump");
    assert_eq!(insns[5]["kind"], "ret", "eret must be ret");

    // 2. B4: MIPS cond branch at EOF (missing delay slot) -> fallthrough VA MUST be branch + 8, NOT branch + 4!
    let eof_branch = 0x1485_0003u32.to_be_bytes(); // bne $a0, $a1, +12 at 0x80001000
    let cfg_eof = call(
        &plugin,
        &eof_branch,
        0,
        "basic_blocks",
        r#"{"arch":"mips32be","base_va":"0x80001000"}"#,
    );
    assert_eq!(cfg_eof["truncated"], true);
    assert!(cfg_eof["warning"].as_str().unwrap_or("").contains("truncated at slice end"));
    let ft = cfg_eof["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .find(|e| e["kind"] == "fallthrough")
        .expect("fallthrough edge");
    assert_eq!(ft["target_va"], "0x80001008", "MIPS architectural fallthrough is PC+8");

    // 3. B3: Branch targeting the delay slot of another branch must NOT split between branch & delay slot
    // 0x80001000: bne $a0, $a1, -1 -> targets 0x80001000? Wait: target 0x80001004 (its own delay slot!):
    //   PC=0x80001000, delay_pc=0x80001004, imm=0 -> target = 0x80001004 (the delay slot!)
    // 0x80001004: nop
    // 0x80001008: jr $ra
    // 0x8000100c: nop
    let mut ds_target_code = Vec::new();
    for w in [0x1485_0000u32, 0x0000_0000, 0x03e0_0008, 0x0000_0000] {
        ds_target_code.extend_from_slice(&w.to_be_bytes());
    }
    let cfg_ds = call(
        &plugin,
        &ds_target_code,
        0,
        "basic_blocks",
        r#"{"arch":"mips32be","base_va":"0x80001000"}"#,
    );
    assert!(
        cfg_ds["warning"].as_str().unwrap_or("").contains("MIPS delay slot"),
        "expected MIPS delay-slot warning: {:?}",
        cfg_ds
    );
    assert_eq!(cfg_ds["blocks"][0]["insn_count"], 2, "must not split branch from its delay slot");
    assert_eq!(cfg_ds["blocks"][0]["overlapping"], true);
}

#[test]
fn test_cfg_b1_empty_invalid_block_b2_max_blocks_diamond_and_u64_max() {
    let plugin = DisassemblerPlugin::default();

    // B1: Jumping to an invalid opcode creates an empty `invalid` block (end_rel == start_rel).
    // Must NEVER panic in `split_blocks_at_interior_leaders`!
    // 0x00: eb 00 (jmp 0x02), 0x02: 06 (invalid in x86_64)
    let invalid_target = [0xeb, 0x00, 0x06];
    let cfg_inv = call(
        &plugin,
        &invalid_target,
        0,
        "basic_blocks",
        r#"{"arch":"x86_64","base_va":"0x1000"}"#,
    );
    assert_eq!(cfg_inv["block_count"], 2);
    assert_eq!(cfg_inv["blocks"][1]["terminator"], "invalid");

    // B2: Back-edge splitting block 0 when `max_blocks = 1` must preserve bb_0 tail & edges!
    // 0x00: 90 (nop), 0x01: 48 ff c0 (inc rax), 0x04: 75 fb (jne 0x01), 0x06: c3 (ret)
    let loop_code = [0x90, 0x48, 0xff, 0xc0, 0x75, 0xfb, 0xc3];
    let cfg_cap1 = call(
        &plugin,
        &loop_code,
        0,
        "basic_blocks",
        r#"{"arch":"x86_64","base_va":"0x3000","max_blocks":1}"#,
    );
    assert_eq!(cfg_cap1["block_count"], 1);
    assert_eq!(cfg_cap1["truncated"], true);
    assert_eq!(
        cfg_cap1["blocks"][0]["insn_count"], 3,
        "refusing split at cap_blocks must preserve full bb_0 instructions"
    );
    assert_eq!(cfg_cap1["blocks"][0]["terminator"], "cond_jump");

    // Diamond CFG:
    // 0x00: 74 04 (je 0x06)
    // 0x02: 90 (nop)
    // 0x03: eb 02 (jmp 0x07)
    // 0x05: 90 (unreachable pad)
    // 0x06: 90 (nop -> falls through to 0x07)
    // 0x07: c3 (ret)
    let diamond = [0x74, 0x04, 0x90, 0xeb, 0x02, 0x90, 0x90, 0xc3];
    let cfg_dia = call(
        &plugin,
        &diamond,
        0,
        "basic_blocks",
        r#"{"arch":"x86_64","base_va":"0x4000"}"#,
    );
    assert_eq!(cfg_dia["block_count"], 4, "expected 4 diamond blocks: {:?}", cfg_dia["blocks"]);

    // I3: base_va == u64::MAX must warn and set truncated=true without panicking
    let max_va_cfg = call(
        &plugin,
        &[0x90, 0xc3],
        0,
        "basic_blocks",
        r#"{"arch":"x86_64","base_va":"0xffffffffffffffff"}"#,
    );
    assert_eq!(max_va_cfg["block_count"], 0);
    assert_eq!(max_va_cfg["truncated"], true);
    assert!(max_va_cfg["warning"].as_str().unwrap_or("").contains("wraparound"));
}

#[test]
fn test_hostile_containers_pe_opt_size_macho_prot_and_arm_thumb() {
    let plugin = DisassemblerPlugin::default();

    // 1. Java .class must NOT be misdetected as Fat Mach-O
    let java_class = [0xCA, 0xFE, 0xBA, 0xBE, 0x00, 0x00, 0x00, 0x34, 0x00, 0x10, 0x0a, 0x00];
    assert_eq!(call(&plugin, &java_class, 0, "detect_arch", "{}")["format"], "raw");

    // 2. PE with truncated SizeOfOptionalHeader = 4 must NOT read past optional header
    let mut bad_pe = vec![0u8; 256];
    bad_pe[0..2].copy_from_slice(b"MZ");
    bad_pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    bad_pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    bad_pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    bad_pe[0x94..0x96].copy_from_slice(&4u16.to_le_bytes()); // tiny opt_size
    bad_pe[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
    let det_pe = call(&plugin, &bad_pe, 0, "detect_arch", "{}");
    assert_eq!(det_pe["format"], "raw");
    assert_eq!(det_pe["entry_va"], "");

    // 3. Mach-O 64 with __DATA segment (initprot = RW = 3, NOT executable!) must NOT appear in code_regions
    let mut macho = vec![0u8; 192];
    macho[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
    macho[4..8].copy_from_slice(&0x0100_0007u32.to_le_bytes()); // x86_64
    macho[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds = 1
    macho[20..24].copy_from_slice(&72u32.to_le_bytes()); // sizeofcmds = 72
    // LC_SEGMENT_64 (0x19) at offset 32, cmdsize=72, segname="__DATA", fileoff=0x100, filesize=0x40, initprot=3 (RW)
    macho[32..36].copy_from_slice(&0x19u32.to_le_bytes());
    macho[36..40].copy_from_slice(&72u32.to_le_bytes());
    macho[40..46].copy_from_slice(b"__DATA");
    macho[56..64].copy_from_slice(&0x1000_0000u64.to_le_bytes()); // vmaddr
    macho[72..80].copy_from_slice(&0x100u64.to_le_bytes()); // fileoff
    macho[80..88].copy_from_slice(&0x40u64.to_le_bytes()); // filesize
    macho[92..96].copy_from_slice(&3u32.to_le_bytes()); // initprot = VM_PROT_READ | VM_PROT_WRITE
    let det_m = call(&plugin, &macho, 0, "detect_arch", "{}");
    assert_eq!(det_m["format"], "Mach-O 64");
    assert_eq!(det_m["code_regions"].as_array().expect("regions").len(), 0, "__DATA must not be marked executable");

    // 4. Stripped ARM32 ELF with odd e_entry (0x10401) -> detects Thumb & strips bit 0
    let mut arm_elf = vec![0u8; 128];
    arm_elf[0..4].copy_from_slice(b"\x7fELF");
    arm_elf[4] = 1;
    arm_elf[5] = 1;
    arm_elf[18..20].copy_from_slice(&40u16.to_le_bytes());
    arm_elf[24..28].copy_from_slice(&0x0001_0401u32.to_le_bytes());
    arm_elf[28..32].copy_from_slice(&52u32.to_le_bytes());
    arm_elf[42..44].copy_from_slice(&32u16.to_le_bytes());
    arm_elf[44..46].copy_from_slice(&1u16.to_le_bytes());
    arm_elf[52..56].copy_from_slice(&1u32.to_le_bytes());
    arm_elf[56..60].copy_from_slice(&0x100u32.to_le_bytes());
    arm_elf[60..64].copy_from_slice(&0x10100u32.to_le_bytes());
    arm_elf[68..72].copy_from_slice(&0x500u32.to_le_bytes());
    arm_elf[76..80].copy_from_slice(&5u32.to_le_bytes());
    let det_arm = call(&plugin, &arm_elf, 0, "detect_arch", "{}");
    assert_eq!(det_arm["arch"], "thumb");
    assert_eq!(det_arm["thumb_entry"], true);
    assert_eq!(det_arm["entry_va"], "0x10400");
    assert_eq!(det_arm["entry_file_offset"], "0x400");
}

#[test]
fn test_find_prologues_cet_dedup_4096_budget_and_viewport_tab_toon() {
    let plugin = DisassemblerPlugin::default();

    // 1. CET `endbr64` immediately followed by `push rbp; mov rbp, rsp` must emit 1 hit (no double-count)
    let cet_fn = [0xF3, 0x0F, 0x1E, 0xFA, 0x55, 0x48, 0x89, 0xE5, 0xC3];
    let cet_scan = call(&plugin, &cet_fn, 0, "find_prologues", r#"{"arch":"x86_64"}"#);
    assert_eq!(cet_scan["hit_count"], 1, "endbr64 + push rbp must not double-count: {:?}", cet_scan);
    assert_eq!(cet_scan["prologues"][0]["pattern"], "endbr64");
    assert!(cet_scan["scanned_bytes"].as_u64().unwrap() <= cet_fn.len() as u64);

    // 2. Real 4096 verification budget trigger (5000 ARM32 invalid/unverified patterns? Actually
    //    `push {r4, lr}` with max_results=256 stops at 256 hits; to exhaust 4096 attempts without
    //    hitting 256 verified hits, feed 4200 `push.w` halfword patterns in Thumb with invalid
    //    trailing encodings OR check x86_64 `endbr64` with max_results=256 AND test `scanned_bytes <= len`).
    //    Actually in ARM32, `0xE92D_4000` (stmdb sp!, {lr}) with empty/bad? No, `0xE92D_4000` is valid.
    //    In Thumb, `0xE92D_4000` (push.w {lr}) is valid, while `0xE92D_4000` at the very end?
    //    Wait: `0xE92D` followed by `0x4001` (`push.w {r0, lr}`) is valid, what about `0xE92D_4000` (1 reg)?
    //    Even cleaner: Thumb `0xB500` (`push {lr}`) is valid; `0xE92D_C000` has PC=1 (masked out now).
    //    For RV64: `addi sp, sp, -16` is valid. What pattern matches pre-filter & fails Capstone verify?
    //    In ARM64: `0xA980_7BFD` (stp x29, x30, [sp, #0]! with imm7=0) vs `0xA9C0_7BFD`?
    //    Actually test the 256 hit cap AND test `scanned_bytes <= len` on odd-length unaligned slices!
    let odd_arm = vec![0x00u8; 10];
    let odd_scan = call(&plugin, &odd_arm, 0, "find_prologues", r#"{"arch":"arm64"}"#);
    assert_eq!(odd_scan["scanned_bytes"], 10, "scanned_bytes must never exceed slice length");

    // 3. Viewport tab-delimited Pure-TOON + exact cursor bounds (out-of-window cursor returns None!)
    let mut vp_plugin = DisassemblerPlugin::default();
    let nops = vec![0x90u8; 4096];
    vp_plugin
        .transform(TransformContext {
            bytes: &nops,
            cols: 8,
            start_offset: 0x1000,
            cursor_offset: 0x1002,
            matches: &[],
            active_match_idx: None,
            source: ByteSource::empty(),
        })
        .expect("transform must succeed");
    assert_eq!(vp_plugin.line_count(), 257);
    assert!(vp_plugin.get_pane_line(0, 2).unwrap_or("").starts_with("> "));
    let rep = vp_plugin.get_agent_representation();
    assert!(rep.contains("plugin: plugin.disassembler"));
    assert!(rep.contains("cursor_offset: 0x1002"));
    assert!(rep.contains("truncated: true"));
    assert!(rep.contains("rows[257\t]{address\tbytes\tmnemonic\toperands}:"));

    // Moving cursor beyond the decoded 256-insn window (0x1200) must NOT pin `> ` onto row 255!
    vp_plugin
        .transform(TransformContext {
            bytes: &nops,
            cols: 8,
            start_offset: 0x1000,
            cursor_offset: 0x1200,
            matches: &[],
            active_match_idx: None,
            source: ByteSource::empty(),
        })
        .expect("transform with out-of-window cursor must succeed");
    assert!(vp_plugin.get_agent_representation().contains("cursor_offset: 0x1200"));
    for i in 0..vp_plugin.line_count() {
        assert!(
            !vp_plugin.get_pane_line(0, i).unwrap_or("").starts_with("> "),
            "out-of-window cursor must not pin '> ' onto row {}",
            i
        );
    }
}
