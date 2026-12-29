//! Stage 4A Integration Tests: C-ABI v3 `FFIByteSource` (`read_at`) across Host,
//! All 4 Backing Modes (`HeapSnapshot`, `Mmap`, `PagedPread`, `derived://`),
//! and All 3 Dynamic `.so` Plugins (`file_inspector`, `disassembler`, `struct_lens`).

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::Instant;

use hexing_unit::abi::{FFIByteSource, FFIStatus, HEXING_ABI_VERSION};
use hexing_unit::backing::{BackingConfig, BackingMode, FileBacking};
use hexing_unit::cli::{
    OutputFormat, PluginToolArgs, SearchArgs, run_plugin_tool_command, run_search_command,
};
use hexing_unit::engine::FileEngine;
use hexing_unit::mcp::McpServer;
use hexing_unit::plugin::PluginManager;
use hexing_unit::plugin_source::{HostByteSourceCtx, host_read_at};
use hexing_unit::slots::SlotOrigin;
use serde_json::{Value, json};

static BUILD_ALL_PLUGINS_ONCE: Once = Once::new();
static NEXT_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn fresh_temp_dir(prefix: &str) -> PathBuf {
    let seq = NEXT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), seq));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn lib_filename(stem: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{}.dylib", stem)
    } else if cfg!(target_os = "windows") {
        format!("{}.dll", stem)
    } else {
        format!("lib{}.so", stem)
    }
}

fn ensure_all_three_plugins_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    BUILD_ALL_PLUGINS_ONCE.call_once(|| {
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "-p",
                "hexing-plugin-file-inspector",
                "-p",
                "hexing-plugin-disassembler",
                "-p",
                "hexing-plugin-struct-lens",
            ])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build all 3 dynamic plugins");
        assert!(status.success(), "cargo build of dynamic plugins failed");
    });
    let debug_dir = manifest_dir.join("target").join("debug");
    let isolated = fresh_temp_dir("hexing_stage4a_plugins");
    for stem in [
        "hexing_plugin_file_inspector",
        "hexing_plugin_disassembler",
        "hexing_plugin_struct_lens",
    ] {
        let fname = lib_filename(stem);
        let src = debug_dir.join(&fname);
        assert!(src.exists(), "missing built plugin at {:?}", src);
        std::fs::copy(&src, isolated.join(&fname)).unwrap();
    }
    isolated
}

fn explicit_backing_cfg(mode: BackingMode) -> BackingConfig {
    BackingConfig {
        mode,
        ..BackingConfig::default()
    }
}

/// Constructs a valid, realistic 3 MiB ELF64 (x86_64, LE) whose `.text`, `.rodata`,
/// `.dynsym`, `.dynstr`, `.shstrtab`, and section header table (`e_shoff`) ALL sit
/// well past 2 MiB (proving zero 1 MiB slice bottleneck).
fn build_large_3mib_elf64() -> Vec<u8> {
    const TOTAL_SIZE: usize = 3 * 1024 * 1024;
    const BASE_VA: u64 = 0x40_0000;
    const PHDR_OFF: usize = 0x40;
    const PHDR_SIZE: usize = 56;
    const INTERP_OFF: usize = 0x200;
    const DYNAMIC_OFF: usize = 0x300;
    const TEXT_OFF: usize = 0x21_0000; // > 2 MiB!
    const RODATA_OFF: usize = 0x22_0000; // > 2 MiB!
    const DYNSYM_OFF: usize = 0x24_0000;
    const DYNSTR_OFF: usize = 0x24_1000;
    const SHSTRTAB_OFF: usize = 0x25_0000;
    const SHDR_OFF: usize = 0x28_0000; // 2.5 MiB!

    let mut buf = vec![0u8; TOTAL_SIZE];

    // ELF64 Header
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN (PIE)
    buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    buf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    buf[24..32].copy_from_slice(&(BASE_VA + TEXT_OFF as u64).to_le_bytes()); // e_entry
    buf[32..40].copy_from_slice(&(PHDR_OFF as u64).to_le_bytes()); // e_phoff
    buf[40..48].copy_from_slice(&(SHDR_OFF as u64).to_le_bytes()); // e_shoff (2.5 MiB!)
    buf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    buf[54..56].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes()); // e_phentsize
    buf[56..58].copy_from_slice(&6u16.to_le_bytes()); // e_phnum = 6
    buf[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    buf[60..62].copy_from_slice(&6u16.to_le_bytes()); // e_shnum
    buf[62..64].copy_from_slice(&5u16.to_le_bytes()); // e_shstrndx = 5 (.shstrtab)

    let write_phdr = |b: &mut [u8], idx: usize, p_type: u32, p_flags: u32, off: u64, va: u64, sz: u64| {
        let p = PHDR_OFF + idx * PHDR_SIZE;
        b[p..p + 4].copy_from_slice(&p_type.to_le_bytes());
        b[p + 4..p + 8].copy_from_slice(&p_flags.to_le_bytes());
        b[p + 8..p + 16].copy_from_slice(&off.to_le_bytes());
        b[p + 16..p + 24].copy_from_slice(&va.to_le_bytes());
        b[p + 24..p + 32].copy_from_slice(&va.to_le_bytes());
        b[p + 32..p + 40].copy_from_slice(&sz.to_le_bytes());
        b[p + 40..p + 48].copy_from_slice(&sz.to_le_bytes());
        b[p + 48..p + 56].copy_from_slice(&0x1000u64.to_le_bytes());
    };

    // PT_LOAD (RX) covering .text at 0x21_0000..0x22_0000
    write_phdr(&mut buf, 0, 1, 5, TEXT_OFF as u64, BASE_VA + TEXT_OFF as u64, 0x1_0000);
    // PT_LOAD (R) covering .rodata..end
    write_phdr(&mut buf, 1, 1, 4, RODATA_OFF as u64, BASE_VA + RODATA_OFF as u64, 0x4_0000);
    // PT_INTERP
    let interp = b"/lib64/ld-linux-x86-64.so.2\0";
    buf[INTERP_OFF..INTERP_OFF + interp.len()].copy_from_slice(interp);
    write_phdr(&mut buf, 2, 3, 4, INTERP_OFF as u64, BASE_VA + INTERP_OFF as u64, interp.len() as u64);
    // PT_DYNAMIC with DT_BIND_NOW (24) + DT_NULL (0), PT_GNU_RELRO, PT_GNU_STACK (NX)
    buf[DYNAMIC_OFF..DYNAMIC_OFF + 8].copy_from_slice(&24i64.to_le_bytes()); // DT_BIND_NOW
    buf[DYNAMIC_OFF + 8..DYNAMIC_OFF + 16].copy_from_slice(&0u64.to_le_bytes());
    write_phdr(&mut buf, 3, 2, 6, DYNAMIC_OFF as u64, BASE_VA + DYNAMIC_OFF as u64, 64);
    write_phdr(&mut buf, 4, 0x6474_e552, 4, DYNAMIC_OFF as u64, BASE_VA + DYNAMIC_OFF as u64, 64); // PT_GNU_RELRO
    write_phdr(&mut buf, 5, 0x6474_e551, 6, 0, 0, 0); // PT_GNU_STACK (RW, no X -> NX=true)

    // .text at 0x21_0000: endbr64; push rbp; mov rbp, rsp; sub rsp, 0x10; leave; ret
    let func_code: &[u8] = &[
        0xf3, 0x0f, 0x1e, 0xfa, // endbr64
        0x55, // push rbp
        0x48, 0x89, 0xe5, // mov rbp, rsp
        0x48, 0x83, 0xec, 0x10, // sub rsp, 0x10
        0xc9, // leave
        0xc3, // ret
    ];
    buf[TEXT_OFF..TEXT_OFF + func_code.len()].copy_from_slice(func_code);

    // .rodata at 0x22_0000: secret string + AES forward S-box prefix (16B) past 2 MiB!
    let secret = b"STAGE4A_DEEP_RODATA_MARKER_OK\0";
    buf[RODATA_OFF..RODATA_OFF + secret.len()].copy_from_slice(secret);
    let aes_sbox_16: [u8; 16] = [
        0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5,
        0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    ];
    buf[RODATA_OFF + 0x100..RODATA_OFF + 0x110].copy_from_slice(&aes_sbox_16);

    // .dynstr at 0x24_1000
    let dynstr = b"\0puts\0stage4a_export_fn\0";
    buf[DYNSTR_OFF..DYNSTR_OFF + dynstr.len()].copy_from_slice(dynstr);

    // .dynsym at 0x24_0000 (3 entries * 24 bytes: STN_UNDEF, import `puts`, export `stage4a_export_fn`)
    // Entry 1 (offset 24): st_name=1 ("puts"), st_info=(STB_GLOBAL<<4)|STT_FUNC (0x12), st_shndx=0 (import)
    let sym1 = DYNSYM_OFF + 24;
    buf[sym1..sym1 + 4].copy_from_slice(&1u32.to_le_bytes());
    buf[sym1 + 4] = 0x12;
    buf[sym1 + 6..sym1 + 8].copy_from_slice(&0u16.to_le_bytes());
    // Entry 2 (offset 48): st_name=6 ("stage4a_export_fn"), st_info=0x12, st_shndx=1 (.text), st_value=BASE_VA+TEXT_OFF
    let sym2 = DYNSYM_OFF + 48;
    buf[sym2..sym2 + 4].copy_from_slice(&6u32.to_le_bytes());
    buf[sym2 + 4] = 0x12;
    buf[sym2 + 6..sym2 + 8].copy_from_slice(&1u16.to_le_bytes());
    buf[sym2 + 8..sym2 + 16].copy_from_slice(&(BASE_VA + TEXT_OFF as u64).to_le_bytes());

    // .shstrtab at 0x25_0000
    let shstrtab = b"\0.text\0.rodata\0.dynsym\0.dynstr\0.shstrtab\0";
    buf[SHSTRTAB_OFF..SHSTRTAB_OFF + shstrtab.len()].copy_from_slice(shstrtab);

    let write_shdr = |b: &mut [u8],
                      idx: usize,
                      sh_name: u32,
                      sh_type: u32,
                      sh_flags: u64,
                      sh_addr: u64,
                      sh_off: u64,
                      sh_size: u64,
                      sh_link: u32,
                      sh_entsize: u64| {
        let p = SHDR_OFF + idx * 64;
        b[p..p + 4].copy_from_slice(&sh_name.to_le_bytes());
        b[p + 4..p + 8].copy_from_slice(&sh_type.to_le_bytes());
        b[p + 8..p + 16].copy_from_slice(&sh_flags.to_le_bytes());
        b[p + 16..p + 24].copy_from_slice(&sh_addr.to_le_bytes());
        b[p + 24..p + 32].copy_from_slice(&sh_off.to_le_bytes());
        b[p + 32..p + 40].copy_from_slice(&sh_size.to_le_bytes());
        b[p + 40..p + 44].copy_from_slice(&sh_link.to_le_bytes());
        b[p + 56..p + 64].copy_from_slice(&sh_entsize.to_le_bytes());
    };

    // 0: NULL
    // 1: .text (name=1, SHT_PROGBITS=1, SHF_ALLOC|SHF_EXECINSTR=6)
    write_shdr(&mut buf, 1, 1, 1, 6, BASE_VA + TEXT_OFF as u64, TEXT_OFF as u64, 0x1000, 0, 0);
    // 2: .rodata (name=7, SHT_PROGBITS=1, SHF_ALLOC=2)
    write_shdr(&mut buf, 2, 7, 1, 2, BASE_VA + RODATA_OFF as u64, RODATA_OFF as u64, 0x2000, 0, 0);
    // 3: .dynsym (name=15, SHT_DYNSYM=11, SHF_ALLOC=2, link=4 (.dynstr), entsize=24)
    write_shdr(&mut buf, 3, 15, 11, 2, BASE_VA + DYNSYM_OFF as u64, DYNSYM_OFF as u64, 72, 4, 24);
    // 4: .dynstr (name=23, SHT_STRTAB=3, SHF_ALLOC=2)
    write_shdr(&mut buf, 4, 23, 3, 2, BASE_VA + DYNSTR_OFF as u64, DYNSTR_OFF as u64, dynstr.len() as u64, 0, 0);
    // 5: .shstrtab (name=31, SHT_STRTAB=3, flags=0)
    write_shdr(&mut buf, 5, 31, 3, 0, 0, SHSTRTAB_OFF as u64, shstrtab.len() as u64, 0, 0);

    buf
}

fn call_mcp_decoded(server: &mut McpServer, name: &str, args: Value) -> Value {
    let res = server
        .handle_tool_call(name, args)
        .unwrap_or_else(|e| panic!("MCP tool '{}' failed: {:?}", name, e));
    let txt = res["content"][0]["text"]
        .as_str()
        .expect("MCP content[0].text must be string");
    toon_format::decode_default(txt)
        .unwrap_or_else(|e| panic!("TOON decode failed for '{}': {}\nraw:\n{}", name, e, txt))
}

#[test]
fn test_abi_v3_layout_invariants() {
    assert_eq!(HEXING_ABI_VERSION, 3);
    assert_eq!(std::mem::size_of::<FFIByteSource>(), 32);
    assert_eq!(std::mem::align_of::<FFIByteSource>(), 8);
}

#[test]
fn test_host_bytesource_all_four_backings_and_mmap_truncation_sigbus_safe() {
    let dir = fresh_temp_dir("hexing_stage4a_backings");
    let file_path = dir.join("payload.bin");
    let mut payload = vec![0u8; 64 * 1024];
    for (i, b) in payload.iter_mut().enumerate() {
        *b = ((i * 31 + 7) & 0xFF) as u8;
    }
    std::fs::write(&file_path, &payload).unwrap();

    for mode in [BackingMode::Snapshot, BackingMode::Mmap, BackingMode::PagedPread] {
        let cfg = explicit_backing_cfg(mode);
        let backing = FileBacking::open(&file_path, &cfg).unwrap();
        let handle = backing.read_handle();
        let host_ctx = HostByteSourceCtx::for_tool(&handle, false);
        let ffi = host_ctx.as_ffi();
        assert_eq!(ffi.total_len, payload.len() as u64);

        let mut out = [0u8; 128];
        let mut got = 0u64;
        let st = unsafe { host_read_at(ffi.ctx, 0x8010, out.as_mut_ptr(), 128, &mut got) };
        assert_eq!(st, FFIStatus::OK);
        assert_eq!(got, 128);
        assert_eq!(&out[..], &payload[0x8010..0x8090]);
    }

    // Derived backing via FileEngine
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&file_path).unwrap();
    let derived_bytes = b"DERIVED_SLOT_BYTESOURCE_TEST_123456".to_vec();
    let derived_res = engine
        .open_derived_slot(
            "derived://test",
            Arc::new(derived_bytes.clone()),
            SlotOrigin {
                source_slot: None,
                source_range: None,
                producer: "stage4a_test".into(),
            },
            true,
        )
        .unwrap();
    let derived_handle = engine
        .slots
        .resolve_target(Some(derived_res.slot_id))
        .unwrap()
        .read_handle();
    let d_ctx = HostByteSourceCtx::for_tool(&derived_handle, false);
    let d_ffi = d_ctx.as_ffi();
    let mut d_out = [0u8; 16];
    let mut d_got = 0u64;
    let st = unsafe { host_read_at(d_ffi.ctx, 8, d_out.as_mut_ptr(), 16, &mut d_got) };
    assert_eq!(st, FFIStatus::OK);
    assert_eq!(d_got, 16);
    assert_eq!(&d_out[..], &derived_bytes[8..24]);

    // Mid-call external truncation on Mmap backing: must NEVER SIGBUS!
    let trunc_path = dir.join("trunc_mmap.bin");
    std::fs::write(&trunc_path, vec![0xABu8; 16 * 1024]).unwrap();
    let mmap_backing =
        FileBacking::open(&trunc_path, &explicit_backing_cfg(BackingMode::Mmap)).unwrap();
    let mmap_handle = mmap_backing.read_handle();
    let m_ctx = HostByteSourceCtx::for_tool(&mmap_handle, false);
    let m_ffi = m_ctx.as_ffi();

    // Truncate file externally down to 4096 bytes while mmap handle is live
    OpenOptions::new()
        .write(true)
        .open(&trunc_path)
        .unwrap()
        .set_len(4096)
        .unwrap();
    let mut trunc_out = [0u8; 256];
    let mut trunc_got = 999u64;
    let st = unsafe { host_read_at(m_ffi.ctx, 8192, trunc_out.as_mut_ptr(), 256, &mut trunc_got) };
    assert_eq!(st, FFIStatus::OK);
    assert_eq!(
        trunc_got, 0,
        "read past externally truncated mmap must cleanly return 0 bytes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_large_3mib_elf64_all_three_plugins_and_tui_views() {
    let dir = fresh_temp_dir("hexing_stage4a_elf3m");
    let plugin_dir = ensure_all_three_plugins_dir();
    let elf_path = dir.join("deep_3mib.elf");
    let elf_bytes = build_large_3mib_elf64();
    std::fs::write(&elf_path, &elf_bytes).unwrap();

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&elf_path).unwrap();
    let mut server = McpServer::new(engine, pm);

    // 1. file_inspector.inspect on 3 MiB ELF (default 64 KiB pre-read + ByteSource!)
    let insp = call_mcp_decoded(&mut server, "plugin_file_inspector__inspect", json!({}));
    assert_eq!(insp["file_size"], 3 * 1024 * 1024);
    assert_eq!(
        insp["container"]["parse_warning"].as_str().unwrap_or(""),
        "",
        "zero parse_warning expected: {:?}",
        insp
    );
    assert_eq!(insp["container"]["arch"], "x86_64");
    assert_eq!(insp["container"]["relro"], "full");
    assert_eq!(insp["container"]["nx"], true);
    assert_eq!(insp["container"]["interpreter"], "/lib64/ld-linux-x86-64.so.2");
    assert!(insp["container"]["section_count"].as_u64().unwrap_or(0) >= 5);
    assert_eq!(insp["container"]["is_stripped"], true);

    // 2. file_inspector.headers with symbols -> real section names, imports, exports!
    let hdrs = call_mcp_decoded(
        &mut server,
        "plugin_file_inspector__sections",
        json!({ "include_symbols": true }),
    );
    let sec_names: Vec<&str> = hdrs["sections"]
        .as_array()
        .expect("sections array")
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(sec_names.contains(&".text"), "missing .text: {:?}", sec_names);
    assert!(sec_names.contains(&".rodata"), "missing .rodata: {:?}", sec_names);
    assert!(sec_names.contains(&".dynsym"), "missing .dynsym: {:?}", sec_names);
    assert!(sec_names.contains(&".shstrtab"), "missing .shstrtab: {:?}", sec_names);
    let imports: Vec<&str> = hdrs["imports"]
        .as_array()
        .expect("imports")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let exports: Vec<&str> = hdrs["exports"]
        .as_array()
        .expect("exports")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(imports.contains(&"puts"), "missing import puts: {:?}", imports);
    assert!(
        exports.contains(&"stage4a_export_fn"),
        "missing export: {:?}",
        exports
    );

    // 3. file_inspector.va_map translates VA in .rodata (> 2 MiB) <-> exact offset!
    let va_res = call_mcp_decoded(
        &mut server,
        "plugin_file_inspector__va_to_offset",
        json!({ "file_offset": "0x220000" }),
    );
    assert_eq!(va_res["found"], true);
    assert_eq!(va_res["mapped"], "0x620000");
    assert_eq!(va_res["section"], ".rodata");

    // 4. file_inspector.strings streams past 2 MiB and tags section=".rodata" + real VA!
    let strs = call_mcp_decoded(
        &mut server,
        "plugin_file_inspector__strings",
        json!({ "filter": "STAGE4A_DEEP" }),
    );
    let hits = strs["strings"].as_array().expect("strings array");
    assert_eq!(hits.len(), 1, "expected deep rodata marker string: {:?}", strs);
    assert_eq!(hits[0]["value"], "STAGE4A_DEEP_RODATA_MARKER_OK");
    assert_eq!(hits[0]["offset"], "0x220000");
    assert_eq!(hits[0]["va"], "0x620000");
    assert_eq!(hits[0]["section"], ".rodata");

    // 4b. Explicit range at 0x220000 STILL gets section=".rodata" + VA via ByteSource!
    let strs_explicit = call_mcp_decoded(
        &mut server,
        "plugin_file_inspector__strings",
        json!({ "offset": "0x220000", "length": 128 }),
    );
    let ehits = strs_explicit["strings"].as_array().expect("explicit strings");
    assert!(
        ehits
            .iter()
            .any(|h| h["value"] == "STAGE4A_DEEP_RODATA_MARKER_OK" && h["section"] == ".rodata"),
        "explicit range strings must retain section/VA metadata: {:?}",
        ehits
    );

    // 5. file_inspector.entropy streams past 2 MiB and detects AES S-box at 0x220100!
    let ent = call_mcp_decoded(&mut server, "plugin_file_inspector__entropy", json!({}));
    assert_eq!(ent["file_size"], 3 * 1024 * 1024);
    let crypto = ent["crypto_constants"].as_array().expect("crypto array");
    assert!(
        crypto.iter().any(|c| c["offset"] == "0x220100"),
        "expected AES S-box hit at 0x220100: {:?}",
        crypto
    );

    // 6. disassembler at offset 0x210000 (> 2 MiB): real container arch + VA + streaming prologues!
    let darch = call_mcp_decoded(&mut server, "plugin_disassembler__detect_arch", json!({}));
    assert_eq!(darch["file_size"], 3 * 1024 * 1024);
    assert_eq!(darch["arch"], "x86_64");
    assert_eq!(darch["entry_file_offset"], "0x210000");

    let dis = call_mcp_decoded(
        &mut server,
        "plugin_disassembler__disasm_at",
        json!({ "offset": "0x210000", "count": 6 }),
    );
    assert_eq!(dis["arch_source"], "container_header");
    assert_eq!(dis["va_source"], "container_section");
    assert_eq!(dis["base_va"], "0x610000");

    let prols = call_mcp_decoded(&mut server, "plugin_disassembler__find_prologues", json!({}));
    let phits = prols["prologues"].as_array().expect("prologues array");
    assert!(
        phits
            .iter()
            .any(|p| p["file_offset"] == "0x210000" && p["va"] == "0x610000"),
        "expected streamed prologue at 0x210000: {:?}",
        phits
    );

    // 7. struct_lens out-of-slice pointer jump via `base: "file_start"` with `length: 64`!
    let ptr_schema = json!({
        "name": "elf_shoff_jump",
        "endian": "le",
        "fields": [
            { "name": "magic", "type": "bytes", "count": 4, "expect": "7f454c46" },
            { "name": "e_shoff", "type": "u64", "offset": "0x28" },
            {
                "name": "rodata_magic_str",
                "type": "cstr",
                "offset": { "from_field": "e_shoff", "base": "file_start", "add": -0x60000 },
                "restore_cursor": true
            }
        ]
    });
    let sl = call_mcp_decoded(
        &mut server,
        "plugin_struct_lens__apply_schema",
        json!({ "offset": 0, "length": 64, "schema": ptr_schema }),
    );
    assert_eq!(sl["parse_errors"], 0, "unexpected parse errors: {:?}", sl);
    assert_eq!(sl["fields"][2]["value"], "STAGE4A_DEEP_RODATA_MARKER_OK");
    assert_eq!(sl["fields"][2]["offset"], "0x220000");
    // restore_cursor out-of-slice hop must NOT corrupt bytes_consumed (e_shoff ends at 0x30 = 48)!
    assert_eq!(sl["bytes_consumed"], 48);
    assert_eq!(sl["bytes_remaining"], 16);

    // 8. TUI views (`File Inspector` + `Disassembler`) with real BackingReadHandle!
    let pm2 = {
        let mut m = PluginManager::new();
        m.scan_plugin_dir(&plugin_dir);
        m
    };
    let handle = FileBacking::open(&elf_path, &BackingConfig::default())
        .unwrap()
        .read_handle();
    let mut fi_view = pm2.create_transformer("plugin.file_inspector").unwrap();
    fi_view
        .transform_bounded_with_source(
            &elf_bytes[..4096],
            1024,
            64,
            0,
            0,
            &[],
            None,
            Some(&handle),
        )
        .unwrap();
    let fi_rep = fi_view.get_agent_representation();
    assert!(
        fi_rep.contains(".shstrtab") && fi_rep.contains("Symbols"),
        "TUI File Inspector view missing deep ELF sections/symbols:\n{}",
        fi_rep
    );

    let mut dis_view = pm2.create_transformer("plugin.disassembler").unwrap();
    dis_view
        .transform_bounded_with_source(
            &elf_bytes[0x21_0000..0x21_0100],
            8,
            32,
            0x21_0000,
            0x21_0000,
            &[],
            None,
            Some(&handle),
        )
        .unwrap();
    let dis_rep = dis_view.get_agent_representation();
    assert!(
        dis_rep.contains("arch_source: container_header") && dis_rep.contains("0x00610000"),
        "TUI Disassembler view at >2MiB must resolve container VA:\n{}",
        dis_rep
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_1gib_sparse_elf64_instant_triage_via_paged_pread() {
    let dir = fresh_temp_dir("hexing_stage4a_1gib");
    let plugin_dir = ensure_all_three_plugins_dir();
    let sparse_path = dir.join("sparse_1gib.elf");

    const ONE_GIB: u64 = 1024 * 1024 * 1024;
    const SHSTRTAB_OFF: u64 = ONE_GIB - 8192;
    const SHDR_OFF: u64 = ONE_GIB - 4096;

    {
        let mut f = File::create(&sparse_path).unwrap();
        f.set_len(ONE_GIB).unwrap();
        // ELF64 header at offset 0 pointing e_shoff to 1 GiB - 4 KiB!
        let mut hdr = [0u8; 64];
        hdr[0..4].copy_from_slice(b"\x7fELF");
        hdr[4] = 2;
        hdr[5] = 1;
        hdr[6] = 1;
        hdr[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        hdr[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
        hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        hdr[40..48].copy_from_slice(&SHDR_OFF.to_le_bytes());
        hdr[52..54].copy_from_slice(&64u16.to_le_bytes());
        hdr[58..60].copy_from_slice(&64u16.to_le_bytes());
        hdr[60..62].copy_from_slice(&2u16.to_le_bytes()); // NULL + .shstrtab
        hdr[62..64].copy_from_slice(&1u16.to_le_bytes());
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&hdr).unwrap();

        f.seek(SeekFrom::Start(SHSTRTAB_OFF)).unwrap();
        f.write_all(b"\0.shstrtab\0").unwrap();

        let mut shdrs = [0u8; 128];
        let s1 = &mut shdrs[64..128];
        s1[0..4].copy_from_slice(&1u32.to_le_bytes()); // ".shstrtab"
        s1[4..8].copy_from_slice(&3u32.to_le_bytes()); // SHT_STRTAB
        s1[24..32].copy_from_slice(&SHSTRTAB_OFF.to_le_bytes());
        s1[32..40].copy_from_slice(&11u64.to_le_bytes());
        f.seek(SeekFrom::Start(SHDR_OFF)).unwrap();
        f.write_all(&shdrs).unwrap();
    }

    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine
        .open_slot_with_options(
            &sparse_path,
            None,
            Some(BackingMode::PagedPread),
            None,
            true,
        )
        .unwrap();
    let mut server = McpServer::new(engine, pm);

    let t0 = Instant::now();
    let hdrs = call_mcp_decoded(&mut server, "plugin_file_inspector__sections", json!({}));
    let elapsed = t0.elapsed();
    assert_eq!(hdrs["file_size"], ONE_GIB);
    let insp1g = call_mcp_decoded(&mut server, "plugin_file_inspector__inspect", json!({}));
    assert_eq!(insp1g["container"]["arch"], "aarch64");
    assert_eq!(hdrs["parse_warning"].as_str().unwrap_or(""), "");
    let secs = hdrs["sections"].as_array().expect("sections");
    assert!(
        secs.iter().any(|s| s["name"] == ".shstrtab"),
        "expected .shstrtab parsed from 1 GiB tail: {:?}",
        secs
    );
    assert!(
        elapsed.as_millis() < 500,
        "1 GiB sparse ELF header parse took too long: {:?}",
        elapsed
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}

#[test]
fn test_ergonomics_stateless_validate_compact_templates_derived_arm64_and_clean_search_preview() {
    let dir = fresh_temp_dir("hexing_stage4a_ergo");
    let plugin_dir = ensure_all_three_plugins_dir();
    let mut pm = PluginManager::new();
    pm.scan_plugin_dir(&plugin_dir);

    // 1. validate_schema MCP schema omits slot_id/offset/length & succeeds with 0 slots open!
    let engine = FileEngine::new(dir.clone(), 4096);
    let mut server = McpServer::new(engine, pm);
    let val_spec = server
        .tool_schemas()
        .into_iter()
        .find(|t| t["name"] == "plugin_struct_lens__validate_schema")
        .expect("validate_schema tool must exist");
    let props = val_spec["inputSchema"]["properties"].as_object().unwrap();
    assert!(!props.contains_key("slot_id"));
    assert!(!props.contains_key("offset"));
    assert!(!props.contains_key("length"));

    // Succeeds with ZERO open slots
    let v_ok = call_mcp_decoded(
        &mut server,
        "plugin_struct_lens__validate_schema",
        json!({ "schema": { "name": "tiny", "fields": [{ "name": "a", "type": "u32" }] } }),
    );
    assert_eq!(v_ok["valid"], true);

    // Rejects unexpected slot_id on slice_policy: none
    assert!(
        server
            .handle_tool_call(
                "plugin_struct_lens__validate_schema",
                json!({ "slot_id": "s1", "schema": { "name": "tiny", "fields": [{ "name": "a", "type": "u32" }] } }),
            )
            .is_err()
    );

    // 2. list_templates(template_id="pe_header") emits compact schema_json with zero `:null`!
    let tpl = call_mcp_decoded(
        &mut server,
        "plugin_struct_lens__list_templates",
        json!({ "template_id": "pe_header" }),
    );
    let schema_json = tpl["schema_json"].as_str().expect("schema_json");
    assert!(
        !schema_json.contains(":null"),
        "compact schema_json still contains null: {}",
        schema_json
    );

    // 3. Raw derived:// slot with ARM64 prologue falls back cleanly to prologue_heuristic!
    let arm64_blob: Vec<u8> = vec![
        0xfd, 0x7b, 0xbf, 0xa9, // stp x29, x30, [sp, #-16]!
        0xfd, 0x03, 0x00, 0x91, // mov x29, sp
        0xc0, 0x03, 0x5f, 0xd6, // ret
    ];
    let d_slot = server
        .engine
        .open_derived_slot(
            "derived://arm64_raw",
            Arc::new(arm64_blob),
            SlotOrigin {
                source_slot: None,
                source_range: None,
                producer: "stage4a_test".into(),
            },
            true,
        )
        .unwrap()
        .slot_id;
    let d_det = call_mcp_decoded(
        &mut server,
        "plugin_disassembler__detect_arch",
        json!({ "slot_id": d_slot.to_string() }),
    );
    assert_eq!(d_det["arch"], "arm64");
    assert_eq!(d_det["arch_source"], "prologue_heuristic");

    // 4. CLI validate_schema works with NO <FILE> argument!
    let mut pm_cli = PluginManager::new();
    pm_cli.scan_plugin_dir(&plugin_dir);
    let cli_val = PluginToolArgs {
        plugin_or_view: "plugin.struct_lens".to_string(),
        tool: "validate_schema".to_string(),
        file: None,
        offset: None,
        length: None,
        args: vec![],
        args_json: Some(
            r#"{"schema":{"name":"s","fields":[{"name":"x","type":"u8"}]}}"#.to_string(),
        ),
        format: OutputFormat::Json,
    };
    let mut out = Vec::new();
    run_plugin_tool_command(&cli_val, &BackingConfig::default(), &pm_cli, 64 * 1024, &mut out)
        .unwrap();
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["valid"], true);

    // 5. CLI search hex-mode preview sanitizes non-UTF-8 binary bytes cleanly (no U+FFFD mojibake!)
    let bin_path = dir.join("binary.bin");
    let mut bin_data = vec![0xFFu8, 0xFE, 0x80, 0x90, 0xCA, 0xFE, 0xBA, 0xBE];
    bin_data.extend_from_slice(b"HELLO");
    bin_data.extend_from_slice(&[0x00, 0x01, 0xED, 0x95, 0x9C]);
    std::fs::write(&bin_path, &bin_data).unwrap();
    let s_args = SearchArgs {
        pattern: "CAFEBABE".to_string(),
        files: vec![bin_path.clone()],
        hex: true,
        literal: false,
        ignore_case: false,
        offset: "0".to_string(),
        length: None,
        max_matches: 10,
        context_bytes: 4,
        format: OutputFormat::Json,
    };
    let mut s_out = Vec::new();
    run_search_command(&s_args, &BackingConfig::default(), &mut s_out).unwrap();
    let s_json: Value = serde_json::from_slice(&s_out).unwrap();
    let preview = s_json["matches"][0]["preview"].as_str().expect("preview");
    assert!(
        !preview.contains('\u{FFFD}'),
        "binary preview must not emit U+FFFD mojibake: {:?}",
        preview
    );
    assert!(
        preview.contains("...."),
        "non-printable bytes should render as dots: {:?}",
        preview
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&plugin_dir);
}
