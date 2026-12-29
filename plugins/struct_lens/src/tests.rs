#[cfg(test)]
mod unit {
    use hexing_plugin_sdk::{ByteSource, HexingPlugin, ToolContext, TransformContext};
    use serde_json::{Value, json};

    use crate::StructLensPlugin;
    use crate::eval::evaluate_schema;
    use crate::format::{FieldStatus, format_f32, format_unix_ts};
    use crate::schema::{
        Endian, MAX_ARRAY_ELEMENTS, MAX_TOOL_ARGS_BYTES, parse_schema_str,
    };
    use crate::templates::{builtin_templates, detect_template, find_template};
    use crate::validate::validate_schema;

    fn call_tool(
        plugin: &StructLensPlugin,
        bytes: &[u8],
        offset: u64,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String, String> {
        plugin.invoke_tool(ToolContext {
            bytes,
            offset,
            tool_name,
            args_json,
            source: ByteSource::empty(),
        })
    }

    fn make_sqlite_header() -> Vec<u8> {
        let mut buf = vec![0u8; 100];
        buf[0..16].copy_from_slice(b"SQLite format 3\0");
        buf[16..18].copy_from_slice(&1u16.to_be_bytes()); // 65536
        buf[18] = 2; // WAL
        buf[19] = 2; // WAL
        buf[20] = 0;
        buf[21] = 64;
        buf[22] = 32;
        buf[23] = 32;
        buf[24..28].copy_from_slice(&7u32.to_be_bytes());
        buf[28..32].copy_from_slice(&12u32.to_be_bytes());
        buf[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8
        buf[68..72].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        buf[92..96].copy_from_slice(&7u32.to_be_bytes());
        buf[96..100].copy_from_slice(&3_045_001u32.to_be_bytes());
        buf
    }

    fn make_png_ihdr() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        buf.extend_from_slice(&13u32.to_be_bytes());
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&1920u32.to_be_bytes());
        buf.extend_from_slice(&1080u32.to_be_bytes());
        buf.push(8); // bit depth
        buf.push(6); // TruecolorAlpha
        buf.push(0); // compression
        buf.push(0); // filter
        buf.push(1); // Adam7
        buf.extend_from_slice(&0xAABB_CCDDu32.to_be_bytes());
        buf
    }

    fn make_zip_local_header(filename: &str, extra: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0x0801u16.to_le_bytes()); // ENCRYPTED | UTF8
        buf.extend_from_slice(&8u16.to_le_bytes()); // Deflate
        buf.extend_from_slice(&0x1234u16.to_le_bytes());
        buf.extend_from_slice(&0x5678u16.to_le_bytes());
        buf.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        buf.extend_from_slice(&100u32.to_le_bytes());
        buf.extend_from_slice(&200u32.to_le_bytes());
        buf.extend_from_slice(&(filename.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        buf.extend_from_slice(filename.as_bytes());
        buf.extend_from_slice(extra);
        buf
    }

    fn make_elf64_header(big_endian: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
        buf[4] = 2; // ELF64
        buf[5] = if big_endian { 2 } else { 1 };
        buf[6] = 1; // EV_CURRENT
        buf[7] = 3; // Linux
        if big_endian {
            buf[16..18].copy_from_slice(&2u16.to_be_bytes()); // EXEC
            buf[18..20].copy_from_slice(&8u16.to_be_bytes()); // MIPS
            buf[20..24].copy_from_slice(&1u32.to_be_bytes());
            buf[24..32].copy_from_slice(&0x0040_1000u64.to_be_bytes());
            buf[52..54].copy_from_slice(&64u16.to_be_bytes());
        } else {
            buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // DYN
            buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86_64
            buf[20..24].copy_from_slice(&1u32.to_le_bytes());
            buf[24..32].copy_from_slice(&0x0000_6D30u64.to_le_bytes());
            buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        }
        buf
    }

    fn make_pe_header(pe32plus: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 0x160];
        buf[0..2].copy_from_slice(b"MZ");
        let lfanew: usize = 0x80;
        buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
        let coff = lfanew + 4;
        let machine: u16 = if pe32plus { 0x8664 } else { 0x014C };
        buf[coff..coff + 2].copy_from_slice(&machine.to_le_bytes());
        buf[coff + 2..coff + 4].copy_from_slice(&5u16.to_le_bytes()); // sections
        buf[coff + 4..coff + 8].copy_from_slice(&1_700_000_000u32.to_le_bytes()); // 2023-11-14T22:13:20Z
        buf[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes()); // size_of_optional_header
        buf[coff + 18..coff + 20].copy_from_slice(&0x0022u16.to_le_bytes()); // EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

        let opt = coff + 20;
        let magic: u16 = if pe32plus { 0x020B } else { 0x010B };
        buf[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
        buf[opt + 2] = 14;
        buf[opt + 3] = 29;
        buf[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // entry
        if pe32plus {
            buf[opt + 24..opt + 32].copy_from_slice(&0x0000_0001_4000_0000u64.to_le_bytes());
        } else {
            buf[opt + 24..opt + 28].copy_from_slice(&0x2000u32.to_le_bytes()); // base_of_data
            buf[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        }
        buf[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // section_alignment
        buf[opt + 36..opt + 40].copy_from_slice(&0x0200u32.to_le_bytes()); // file_alignment
        buf[opt + 56..opt + 60].copy_from_slice(&0x8000u32.to_le_bytes()); // size_of_image
        buf[opt + 68..opt + 70].copy_from_slice(&3u16.to_le_bytes()); // WindowsCui
        buf
    }

    #[test]
    fn all_eight_builtin_templates_compile_and_validate() {
        let templates = builtin_templates();
        assert_eq!(templates.len(), 8);
        for tpl in templates {
            let check = validate_schema(&tpl.schema);
            assert!(
                check.valid,
                "template '{}' failed validation: {:?}",
                tpl.id, check.errors
            );
            assert!(!tpl.compact_json.is_empty());
        }
    }

    #[test]
    fn sqlite_header_and_btree_page_decode_accurately() {
        let hdr = make_sqlite_header();
        let tpl = detect_template(&hdr, 0).expect("sqlite_header must match");
        assert_eq!(tpl.id, "sqlite_header");
        let eval = evaluate_schema(&tpl.schema, &hdr, 0, None, 256);
        assert_eq!(eval.bytes_consumed, 100);
        assert_eq!(eval.bytes_remaining, 0);
        assert_eq!(eval.valid_assertions, 4);
        assert_eq!(eval.failed_assertions, 0);
        let page_size = eval.fields.iter().find(|f| f.path == "page_size").unwrap();
        assert_eq!(page_size.value, "1 (65536 (0x0001))");

        // Interior table page (0x05) has right_most_pointer + 2 cell pointers
        let mut interior = Vec::new();
        interior.push(0x05);
        interior.extend_from_slice(&0u16.to_be_bytes());
        interior.extend_from_slice(&2u16.to_be_bytes());
        interior.extend_from_slice(&0x0F00u16.to_be_bytes());
        interior.push(0);
        interior.extend_from_slice(&0x0000_0042u32.to_be_bytes());
        interior.extend_from_slice(&0x0F10u16.to_be_bytes());
        interior.extend_from_slice(&0x0F20u16.to_be_bytes());

        let btree = find_template("sqlite_btree_page").unwrap();
        let eval_int = evaluate_schema(&btree.schema, &interior, 4096, None, 256);
        assert!(eval_int.fields.iter().any(|f| f.path == "right_most_pointer"));
        assert!(eval_int.fields.iter().any(|f| f.path == "cell_pointers[1]"));

        // Leaf table page (0x0d) skips right_most_pointer
        let mut leaf = Vec::new();
        leaf.push(0x0D);
        leaf.extend_from_slice(&0u16.to_be_bytes());
        leaf.extend_from_slice(&1u16.to_be_bytes());
        leaf.extend_from_slice(&0x0FE0u16.to_be_bytes());
        leaf.push(0);
        leaf.extend_from_slice(&0x0FE0u16.to_be_bytes());
        let eval_leaf = evaluate_schema(&btree.schema, &leaf, 8192, None, 256);
        assert!(!eval_leaf.fields.iter().any(|f| f.path == "right_most_pointer"));
        assert_eq!(eval_leaf.bytes_consumed, 10);
    }

    #[test]
    fn png_ihdr_and_large_idat_chunk_cursor_advance() {
        let ihdr = make_png_ihdr();
        let tpl = detect_template(&ihdr, 0).expect("png_ihdr must match");
        assert_eq!(tpl.id, "png_ihdr");
        let eval = evaluate_schema(&tpl.schema, &ihdr, 0, None, 256);
        assert_eq!(eval.bytes_consumed, 33);
        assert_eq!(eval.valid_assertions, 5);
        assert_eq!(eval.failed_assertions, 0);

        // Large 100 KiB IDAT chunk (> 64 KiB preview cap): logical cursor must still land on crc32!
        let payload_len: usize = 100 * 1024;
        let mut chunk = Vec::with_capacity(payload_len + 12);
        chunk.extend_from_slice(&(payload_len as u32).to_be_bytes());
        chunk.extend_from_slice(b"IDAT");
        chunk.resize(8 + payload_len, 0xAA);
        chunk.extend_from_slice(&0xCAFE_BABEu32.to_be_bytes());

        let chunk_tpl = detect_template(&chunk, 33).expect("png_chunk must match at offset > 0");
        assert_eq!(chunk_tpl.id, "png_chunk");
        let eval_chunk = evaluate_schema(&chunk_tpl.schema, &chunk, 33, None, 256);
        let data_field = eval_chunk.fields.iter().find(|f| f.path == "data").unwrap();
        assert_eq!(data_field.status, FieldStatus::Capped);
        assert_eq!(data_field.size, payload_len);
        let crc = eval_chunk.fields.iter().find(|f| f.path == "crc32").unwrap();
        assert_eq!(crc.start_off, 33 + 8 + payload_len as u64);
        assert_eq!(crc.value, "0xcafebabe");
    }

    #[test]
    fn zip_elf64_le_be_and_pe32_pe32plus_templates() {
        // ZIP with 0-len extra
        let zip = make_zip_local_header("hello.txt", &[]);
        let ztpl = detect_template(&zip, 0).unwrap();
        assert_eq!(ztpl.id, "zip_local_header");
        let zeval = evaluate_schema(&ztpl.schema, &zip, 0, None, 256);
        assert_eq!(zeval.failed_assertions, 0);
        assert_eq!(zeval.parse_errors, 0);
        let flags = zeval.fields.iter().find(|f| f.path == "flags").unwrap();
        assert!(flags.value.contains("ENCRYPTED"));
        assert!(flags.value.contains("UTF8"));
        let fname = zeval.fields.iter().find(|f| f.path == "filename").unwrap();
        assert_eq!(fname.value, "hello.txt");

        // ELF64 LE and BE via endian_switch, plus ELF32 rejected
        let elf_le = make_elf64_header(false);
        let elf_be = make_elf64_header(true);
        let mut elf32 = elf_le.clone();
        elf32[4] = 1;
        assert!(detect_template(&elf32, 0).is_none(), "ELF32 must not match elf64_header");

        let etpl = detect_template(&elf_le, 0).unwrap();
        assert_eq!(etpl.id, "elf64_header");
        let ele = evaluate_schema(&etpl.schema, &elf_le, 0, None, 256);
        let ebe = evaluate_schema(&etpl.schema, &elf_be, 0, None, 256);
        assert!(ele.fields.iter().find(|f| f.path == "header.e_machine").unwrap().value.contains("x86_64"));
        assert!(ebe.fields.iter().find(|f| f.path == "header.e_machine").unwrap().value.contains("MIPS"));
        assert_eq!(ebe.fields.iter().find(|f| f.path == "header.e_entry").unwrap().value, "0x401000");

        // PE32 & PE32+ plus raw DOS stub rejected
        let pe64 = make_pe_header(true);
        let pe32 = make_pe_header(false);
        let mut raw_dos = vec![0u8; 0x100];
        raw_dos[0..2].copy_from_slice(b"MZ");
        raw_dos[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        assert!(detect_template(&raw_dos, 0).is_none(), "DOS stub without PE\\0\\0 must not match");

        let ptpl = detect_template(&pe64, 0).unwrap();
        assert_eq!(ptpl.id, "pe_header");
        let e64 = evaluate_schema(&ptpl.schema, &pe64, 0, None, 256);
        let e32 = evaluate_schema(&ptpl.schema, &pe32, 0, None, 256);
        assert_eq!(e64.failed_assertions, 0);
        assert_eq!(e32.failed_assertions, 0);
        assert!(e64.fields.iter().any(|f| f.path == "nt_headers.optional_header.pe32plus.image_base" && f.value == "0x140000000"));
        assert!(e32.fields.iter().any(|f| f.path == "nt_headers.optional_header.pe32.base_of_data" && f.value == "0x2000"));
        assert!(e64.fields.iter().any(|f| f.path == "nt_headers.optional_header.windows.nt.subsystem" && f.value.contains("WindowsCui")));
        assert!(e64.fields.iter().any(|f| f.path == "nt_headers.time_date_stamp" && f.value == "2023-11-14T22:13:20Z"));
    }

    #[test]
    fn json_toml_bom_parity_and_tlv_stream() {
        let toml_src = "\u{FEFF}name = \"pkt\"\nendian = \"be\"\n[[fields]]\nname = \"magic\"\ntype = \"u16\"\ndisplay = \"hex\"\nexpect = \"0x1337\"\n[[fields]]\nname = \"len\"\ntype = \"u8\"\n[[fields]]\nname = \"body\"\ntype = \"ascii\"\ncount_field = \"len\"\n";
        let json_src = r#"{"name":"pkt","endian":"be","fields":[{"name":"magic","type":"u16","display":"hex","expect":"0x1337"},{"name":"len","type":"u8"},{"name":"body","type":"ascii","count_field":"len"}]}"#;

        let s_toml = parse_schema_str(toml_src).unwrap();
        let s_json = parse_schema_str(json_src).unwrap();
        let data = b"\x13\x37\x04TESTtrailing";
        let e_toml = evaluate_schema(&s_toml, data, 0x100, None, 256);
        let e_json = evaluate_schema(&s_json, data, 0x100, None, 256);

        assert_eq!(e_toml.fields.len(), e_json.fields.len());
        for (a, b) in e_toml.fields.iter().zip(e_json.fields.iter()) {
            assert_eq!(a.path, b.path);
            assert_eq!(a.value, b.value);
            assert_eq!(a.status, b.status);
        }
        assert_eq!(e_toml.bytes_consumed, 7);
        assert_eq!(e_toml.bytes_remaining, 8);
        assert_eq!(e_toml.next_offset, 0x107);
        assert_eq!(e_toml.tail_preview_ascii, "trailing");

        // TLV stream
        let tlv_tpl = find_template("tlv_stream").unwrap();
        let tlv_bytes = [0x00, 0x01, 0x00, 0x02, 0xAA, 0xBB, 0x00, 0x02, 0x00, 0x01, 0xCC];
        let tlv_eval = evaluate_schema(&tlv_tpl.schema, &tlv_bytes, 0, None, 256);
        assert_eq!(tlv_eval.fields.len(), 6);
        assert_eq!(tlv_eval.bytes_consumed, 11);
    }

    #[test]
    fn offset_jumps_restore_cursor_and_expect_scoping() {
        let schema_json = r#"{
          "name": "jump_test",
          "endian": "le",
          "fields": [
            { "name": "ptr", "type": "u8", "expect": "99" },
            { "name": "peek", "type": "u16", "offset": { "from_field": "ptr", "base": "slice_start" }, "restore_cursor": true },
            { "name": "after_restore", "type": "u8" },
            { "name": "oob_peek", "type": "u32", "offset": "0xffff", "restore_cursor": true },
            { "name": "still_at_cursor", "type": "u8" }
          ]
        }"#;
        let schema = parse_schema_str(schema_json).unwrap();
        assert!(validate_schema(&schema).valid);
        let data = [4u8, 0x11, 0x22, 0x33, 0x34, 0x12];
        let eval = evaluate_schema(&schema, &data, 0, None, 256);
        // ptr expected 99, got 4 -> mismatch, yet STILL bound into scope for peek!
        assert_eq!(eval.failed_assertions, 1);
        assert_eq!(eval.fields[0].status, FieldStatus::Mismatch);
        assert_eq!(eval.fields[1].value, "4660"); // 0x1234 at offset 4
        assert_eq!(eval.fields[2].start_off, 1);
        assert_eq!(eval.fields[2].value, "17"); // 0x11
        assert_eq!(eval.fields[3].status, FieldStatus::Oob);
        assert_eq!(eval.fields[4].start_off, 2); // cursor preserved even after OOB restore_cursor!
        assert_eq!(eval.fields[4].value, "34"); // 0x22
    }

    #[test]
    fn formatters_unix_ts_ipv4_ipv6_float_cstr_utf16() {
        assert_eq!(format_unix_ts(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_ts(-86_400), "1969-12-31T00:00:00Z");
        assert_eq!(format_unix_ts(1_709_164_800), "2024-02-29T00:00:00Z");
        assert!(format_unix_ts(i128::MAX).contains("out-of-range"));
        assert!(format_f32(&f32::NAN.to_le_bytes(), Endian::Le).unwrap().starts_with("NaN (0x"));

        let schema_json = r#"{
          "name": "fmt_test",
          "endian": "be",
          "fields": [
            { "name": "ip4", "type": "u32", "display": "ipv4" },
            { "name": "ip6", "type": "bytes", "count": 16, "display": "ipv6" },
            { "name": "label", "type": "cstr", "max_len": 16 },
            { "name": "wide", "type": "utf16le", "null_terminated": true }
          ]
        }"#;
        let schema = parse_schema_str(schema_json).unwrap();
        assert!(validate_schema(&schema).valid);
        let mut data = Vec::new();
        data.extend_from_slice(&[192, 168, 1, 42]);
        data.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        data.extend_from_slice(b"hi\x1b[31m\0");
        data.extend_from_slice(&[b'O', 0, b'K', 0, 0, 0]);
        let eval = evaluate_schema(&schema, &data, 0, None, 256);
        assert_eq!(eval.fields[0].value, "192.168.1.42");
        assert_eq!(eval.fields[1].value, "::1");
        assert!(!eval.fields[2].value.contains('\x1b'));
        assert_eq!(eval.fields[3].value, "OK");
    }

    #[test]
    fn adversarial_cycles_dag_dos_caps_and_preparse_guard() {
        // 1. Cycle A -> B -> A rejected
        let cyclic = r#"{
          "name": "cyc",
          "structs": {
            "A": [{ "name": "b", "type": "struct", "struct_ref": "B" }],
            "B": [{ "name": "a", "type": "struct", "struct_ref": "A" }]
          },
          "fields": [{ "name": "root", "type": "struct", "struct_ref": "A" }]
        }"#;
        let check = validate_schema(&parse_schema_str(cyclic).unwrap());
        assert!(!check.valid);
        assert!(check.errors.iter().any(|e| e.contains("cyclic")));

        // 2. Exponential DAG finishes in O(V+E) and rejects depth > 16
        let mut structs = serde_json::Map::new();
        for i in 0..20 {
            let next = format!("S{}", i + 1);
            let fields = if i < 19 {
                json!([
                    {"name": "a", "type": "struct", "struct_ref": next},
                    {"name": "b", "type": "struct", "struct_ref": next}
                ])
            } else {
                json!([{"name": "leaf", "type": "u8"}])
            };
            structs.insert(format!("S{}", i), fields);
        }
        let dag_val = json!({
            "name": "dag",
            "structs": structs,
            "fields": [{"name": "r", "type": "struct", "struct_ref": "S0"}]
        });
        let dag_check = validate_schema(&crate::schema::parse_schema_json_value(&dag_val).unwrap());
        assert!(!dag_check.valid);
        assert!(dag_check.errors.iter().any(|e| e.contains("nesting depth")));

        // 3. Unknown field rejected
        let typo = r#"{"name":"t","fields":[{"name":"x","type":"bytes","count_feild":"y"}]}"#;
        assert!(parse_schema_str(typo).is_err());

        // 4. Duplicate numeric enum keys rejected
        let dup_enum = r#"{"name":"d","enums":{"E":{"0x10":"A","16":"B"}},"fields":[{"name":"x","type":"u8","enum_ref":"E"}]}"#;
        let dup_check = validate_schema(&parse_schema_str(dup_enum).unwrap());
        assert!(!dup_check.valid);
        assert!(dup_check.errors.iter().any(|e| e.contains("duplicate numeric key")));

        // 5. count_field = 0xFFFFFFFF capped at MAX_ARRAY_ELEMENTS
        let huge_arr = r#"{"name":"h","fields":[{"name":"n","type":"u32"},{"name":"arr","type":"array","element_type":"u8","count_field":"n"}]}"#;
        let mut bytes = vec![0xFFu8; 600];
        bytes[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let eval_arr = evaluate_schema(&parse_schema_str(huge_arr).unwrap(), &bytes, 0, None, 512);
        assert!(eval_arr.truncated);
        assert_eq!(eval_arr.fields.len(), 1 + MAX_ARRAY_ELEMENTS);

        // 6. Zero-progress repeat_until_eof halts immediately
        let zero_prog = r#"{"name":"z","structs":{"Z":[{"name":"p","type":"padding","count":0}]},"fields":[{"name":"r","type":"array","struct_ref":"Z","repeat_until_eof":true}]}"#;
        let eval_zp = evaluate_schema(&parse_schema_str(zero_prog).unwrap(), &[1, 2, 3, 4], 0, None, 256);
        assert!(eval_zp.warning.as_deref().unwrap_or("").contains("zero-length"));

        // 7. Pre-parse args_json size guard
        let plugin = StructLensPlugin::default();
        let huge_args = " ".repeat(MAX_TOOL_ARGS_BYTES + 16);
        let err = call_tool(&plugin, &[], 0, "list_templates", &huge_args).unwrap_err();
        assert!(err.contains("exceeds limit"));
    }

    #[test]
    fn viewport_auto_template_probe_cursor_and_zero_file_list_templates() {
        let mut plugin = StructLensPlugin::default();

        // list_templates succeeds with empty slice (zero-file MCP!)
        let list_raw = call_tool(&plugin, &[], 0, "list_templates", "{}").unwrap();
        let list_val: Value = serde_json::from_str(&list_raw).unwrap();
        assert_eq!(list_val["template_count"].as_u64(), Some(8));
        assert_eq!(list_val["matched_templates"].as_array().unwrap().len(), 0);

        // Auto-match SQLite header + Pure-TOON round-trip
        let hdr = make_sqlite_header();
        plugin
            .transform(TransformContext {
                bytes: &hdr,
                start_offset: 0,
                cursor_offset: 16, // page_size
                cols: 64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert!(plugin.line_count() >= 20);
        let rep = plugin.get_agent_representation();
        assert!(rep.contains("template: sqlite_header"));
        let decoded: Value = toon_format::decode_default(rep).expect("agent rep must decode as Pure-TOON");
        assert_eq!(decoded["template"].as_str(), Some("sqlite_header"));

        // Active cursor indicator on page_size (line 2: 0=banner, 1=magic, 2=page_size)
        assert!(plugin.get_pane_line(0, 2).unwrap().starts_with("> page_size"));

        // Raw Scalar Probe fallback on unrecognized bytes + cursor move refreshes anchor
        let random = [0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A];
        plugin
            .transform(TransformContext {
                bytes: &random,
                start_offset: 0x100,
                cursor_offset: 0x102,
                cols: 64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert!(plugin.get_agent_representation().contains("template: raw_probe"));
        assert_eq!(plugin.get_pane_line(1, 1), Some("0x00000102"));
        assert_eq!(plugin.get_pane_line(3, 1), Some("43")); // byte at 0x102 = 'C' = 0x43
    }

    #[test]
    fn when_operators_bitflags_none_and_tool_contracts() {
        let schema_json = r#"{
          "name": "when_ops",
          "endian": "le",
          "bitflags": { "F": { "0x01": "A", "0x04": "C" } },
          "fields": [
            { "name": "f", "type": "u8", "flags_ref": "F" },
            { "name": "a_set", "type": "u8", "when": { "field": "f", "op": "bit_set", "value": "0x01" } },
            { "name": "b_clear", "type": "u8", "when": { "field": "f", "op": "bit_clear", "value": "0x02" } },
            { "name": "gt_zero", "type": "u8", "when": { "field": "f", "op": "gt", "value": 0 } },
            { "name": "le_zero", "type": "u8", "when": { "field": "f", "op": "le", "value": 0 } }
          ]
        }"#;
        let schema = parse_schema_str(schema_json).unwrap();
        assert!(validate_schema(&schema).valid);

        // f = 0x00 -> 0x0 (NONE), a_set skipped, b_clear emitted, gt_zero skipped, le_zero emitted
        let e0 = evaluate_schema(&schema, &[0x00, 0xAA, 0xBB], 0, None, 256);
        assert_eq!(e0.fields[0].value, "0x00 (NONE)");
        assert!(e0.fields.iter().any(|f| f.path == "b_clear"));
        assert!(e0.fields.iter().any(|f| f.path == "le_zero"));
        assert!(!e0.fields.iter().any(|f| f.path == "a_set"));
        assert!(!e0.fields.iter().any(|f| f.path == "gt_zero"));

        // f = 0x09 -> A | 0x8 (residual unknown bit preserved!)
        let e9 = evaluate_schema(&schema, &[0x09, 1, 2, 3], 0, None, 256);
        assert!(e9.fields[0].value.contains("A"));
        assert!(e9.fields[0].value.contains("0x8"));
        assert!(e9.fields.iter().any(|f| f.path == "a_set"));
        assert!(e9.fields.iter().any(|f| f.path == "gt_zero"));

        // Tool contract checks: list_templates(template_id), validate_schema invalid, apply_schema XOR
        let plugin = StructLensPlugin::default();
        let tpl_resp: Value = serde_json::from_str(
            &call_tool(&plugin, &[], 0, "list_templates", r#"{"template_id":"pe_header"}"#).unwrap()
        ).unwrap();
        let compact = tpl_resp["schema_json"].as_str().unwrap();
        assert!(!compact.contains('\n'));
        assert!(call_tool(&plugin, &[], 0, "list_templates", r#"{"template_id":"nope"}"#).is_err());

        let val_resp: Value = serde_json::from_str(
            &call_tool(&plugin, &[], 0, "validate_schema", r#"{"schema":"not valid toml ===["}"#).unwrap()
        ).unwrap();
        assert_eq!(val_resp["valid"].as_bool(), Some(false));
        assert!(!val_resp["errors"].as_array().unwrap().is_empty());

        // XOR: both template and schema rejected
        let both_err = call_tool(&plugin, 
            &[0; 16],
            0,
            "apply_schema",
            r#"{"template":"tlv_stream","schema":{"name":"x","fields":[{"name":"a","type":"u8"}]}}"#,
        );
        assert!(both_err.is_err());

        // endian override accepts "big" / "little"
        let big_resp: Value = serde_json::from_str(
            &call_tool(&plugin, 
                &[0x12, 0x34],
                0,
                "apply_schema",
                r#"{"schema":{"name":"x","fields":[{"name":"v","type":"u16","display":"hex"}]},"endian":"big"}"#,
            ).unwrap()
        ).unwrap();
        assert_eq!(big_resp["endian"].as_str(), Some("be"));
        assert_eq!(big_resp["fields"][0]["value"].as_str(), Some("0x1234"));
    }

    #[test]
    fn audit_remediations_eval_max_rows_utf16_expect_and_array_when() {
        // 1. max_rows sets truncated=true and warning!
        let ten_fields = r#"{"name":"ten","fields":[
          {"name":"f0","type":"u8"},{"name":"f1","type":"u8"},{"name":"f2","type":"u8"},
          {"name":"f3","type":"u8"},{"name":"f4","type":"u8"},{"name":"f5","type":"u8"}
        ]}"#;
        let eval = evaluate_schema(&parse_schema_str(ten_fields).unwrap(), &[1,2,3,4,5,6], 0, None, 3);
        assert_eq!(eval.fields.len(), 3);
        assert!(eval.truncated, "max_rows cap must set truncated=true");
        assert!(eval.warning.as_deref().unwrap_or("").contains("capped at 3 rows"));

        // 2. UTF-16 expect compares raw unsanitized text (control byte 0x01 must NOT match ".")
        let u16_schema = r#"{"name":"u16e","fields":[{"name":"s","type":"utf16le","count":3,"expect":"A.B"}]}"#;
        let raw_ctrl = [b'A', 0, 0x01, 0, b'B', 0];
        let e_u16 = evaluate_schema(&parse_schema_str(u16_schema).unwrap(), &raw_ctrl, 0, None, 32);
        assert_eq!(e_u16.fields[0].status, FieldStatus::Mismatch);
        assert_eq!(e_u16.failed_assertions, 1);

        // 3. array.element.when honored at runtime
        let arr_when = r#"{"name":"aw","fields":[
          {"name":"flag","type":"u8"},
          {"name":"items","type":"array","count":2,"element":{"type":"u8","when":{"field":"flag","op":"eq","value":1}}}
        ]}"#;
        let s_aw = parse_schema_str(arr_when).unwrap();
        assert!(validate_schema(&s_aw).valid);
        let e_skip = evaluate_schema(&s_aw, &[0, 0xAA, 0xBB], 0, None, 32);
        assert_eq!(e_skip.fields.len(), 1);
        let e_take = evaluate_schema(&s_aw, &[1, 0xAA, 0xBB], 0, None, 32);
        assert_eq!(e_take.fields.len(), 3);

        // 4. OffsetSpec::Relative round-trips faithfully via JSON Serialize/Deserialize
        let rel_src = r#"{"name":"rel","fields":[{"name":"a","type":"u8","offset":"+4"},{"name":"b","type":"u8","offset":"-2"}]}"#;
        let rel_parsed = parse_schema_str(rel_src).unwrap();
        let re_json = serde_json::to_string(&rel_parsed).unwrap();
        let re_parsed = parse_schema_str(&re_json).unwrap();
        let e1 = evaluate_schema(&rel_parsed, &[0,1,2,3,4,5,6], 0, None, 32);
        let e2 = evaluate_schema(&re_parsed, &[0,1,2,3,4,5,6], 0, None, 32);
        assert_eq!(e1.fields[0].start_off, 4);
        assert_eq!(e2.fields[0].start_off, 4);
        assert_eq!(e1.fields[1].start_off, 3);
        assert_eq!(e2.fields[1].start_off, 3);

        // 5. BE ELF64 reports effective endian "be"
        let elf_be = make_elf64_header(true);
        let etpl = find_template("elf64_header").unwrap();
        let ebe = evaluate_schema(&etpl.schema, &elf_be, 0, None, 256);
        assert_eq!(ebe.endian, Endian::Be);
    }

    #[test]
    fn audit_remediations_validation_security_and_templates() {
        // 1. parse_hex_bytes rejects "+f"
        assert!(crate::schema::parse_hex_bytes("+f", 16).is_err());

        // 2. Deep inline struct nesting rejected by validate_schema (not bypassed)
        let mut nested = json!({"name": "leaf", "type": "u8"});
        for i in 0..18 {
            nested = json!({"name": format!("s{}", i), "type": "struct", "fields": [nested]});
        }
        let deep_val = json!({"name": "deep", "fields": [nested]});
        let parsed_deep = crate::schema::parse_schema_json_value(&deep_val);
        assert!(parsed_deep.is_err() || !validate_schema(&parsed_deep.unwrap()).valid);

        // 3. Oversized when.in list rejected
        let big_list: Vec<u64> = (0..80).collect();
        let when_val = json!({
            "name": "bigin",
            "fields": [
                {"name": "a", "type": "u8"},
                {"name": "b", "type": "u8", "when": {"field": "a", "op": "in", "value": big_list}}
            ]
        });
        assert!(crate::schema::parse_schema_json_value(&when_val).is_err());

        // 4. Null schema/max_rows in apply_schema accepted cleanly
        let plugin = StructLensPlugin::default();
        let resp = call_tool(&plugin, 
            &make_sqlite_header(),
            0,
            "apply_schema",
            r#"{"template":"sqlite_header","schema":null,"max_rows":null}"#,
        );
        assert!(resp.is_ok(), "schema:null and max_rows:null must be accepted: {:?}", resp);

        // 5. PNG chunk matcher enforces spec fixed lengths (bogus IEND len=5 rejected; valid IEND len=0 accepted)
        let bogus_iend = [0, 0, 0, 5, b'I', b'E', b'N', b'D', 0, 0, 0, 0];
        assert!(detect_template(&bogus_iend, 33).is_none());
        let valid_iend = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
        assert_eq!(detect_template(&valid_iend, 33).map(|t| t.id), Some("png_chunk"));

        // 6. PE ROM (0x0107) skips windows.nt without 8-byte misalignment; tiny PE (e_lfanew=0x20) matches!
        let mut pe_rom = make_pe_header(true);
        pe_rom[0x80 + 24..0x80 + 26].copy_from_slice(&0x0107u16.to_le_bytes());
        let ptpl = find_template("pe_header").unwrap();
        let erom = evaluate_schema(&ptpl.schema, &pe_rom, 0, None, 256);
        assert!(erom.fields.iter().any(|f| f.path == "nt_headers.optional_header.opt_magic" && f.value.contains("ROM")));
        assert!(!erom.fields.iter().any(|f| f.path.contains("subsystem")));

        let mut tiny_pe = vec![0u8; 0x80];
        tiny_pe[0..2].copy_from_slice(b"MZ");
        tiny_pe[0x3C..0x40].copy_from_slice(&0x20u32.to_le_bytes());
        tiny_pe[0x20..0x24].copy_from_slice(b"PE\0\0");
        assert_eq!(detect_template(&tiny_pe, 0).map(|t| t.id), Some("pe_header"));
    }

    #[test]
    fn audit_remediations_viewport_cache_past_4096_and_probe_cursor_move() {
        let mut plugin = StructLensPlugin::default();
        let mut buf = vec![0x11u8; 5200];
        buf[5000] = 0xAA;

        // First render with cursor at 5000 (past 4096B!)
        plugin
            .transform(TransformContext {
                bytes: &buf,
                start_offset: 0,
                cursor_offset: 5000,
                cols: 64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert_eq!(plugin.get_pane_line(3, 1), Some("aa"));

        // Mutate byte at 5000 while keeping first 4096 bytes identical -> cache MUST invalidate!
        buf[5000] = 0xBB;
        plugin
            .transform(TransformContext {
                bytes: &buf,
                start_offset: 0,
                cursor_offset: 5000,
                cols: 64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        assert_eq!(plugin.get_pane_line(3, 1), Some("bb"));

        // Move cursor to 5198 (only 2 bytes remaining -> dynamic ascii[2]!)
        plugin
            .transform(TransformContext {
                bytes: &buf,
                start_offset: 0,
                cursor_offset: 5198,
                cols: 64,
                matches: &[],
                active_match_idx: None,
                source: ByteSource::empty(),
            })
            .unwrap();
        let rep = plugin.get_agent_representation();
        assert!(rep.contains("ascii[2]"));
        let decoded: Value = toon_format::decode_default(rep).unwrap();
        assert_eq!(decoded["template"].as_str(), Some("raw_probe"));
    }
}
