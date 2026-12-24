//! Fast magic/MIME format signature detection (pure byte-slice, zero decompression).

const MIN_CAFEBABE_LEN: usize = 8;
const MAX_FAT_ARCH_COUNT: u32 = 32;
const MIN_JAVA_MAJOR_VERSION: u16 = 45;
const TAR_USTAR_OFFSET: usize = 257;
const TAR_USTAR_LEN: usize = 5;
const TEXT_SNIFF_LIMIT: usize = 512;
const ASCII_PRINTABLE_MIN: u8 = 0x20;
const ASCII_PRINTABLE_MAX: u8 = 0x7E;
const MIN_TEXT_RATIO_NUM: usize = 9;
const MIN_TEXT_RATIO_DEN: usize = 10;
const U32_LEN: usize = 4;

const MAGIC_ELF: &[u8] = b"\x7FELF";
const MAGIC_PE_MZ: &[u8] = b"MZ";
const MAGIC_AR: &[u8] = b"!<arch>\n";
const MAGIC_ZIP: &[u8] = b"PK\x03\x04";
const MAGIC_ZIP_EMPTY: &[u8] = b"PK\x05\x06";
const MAGIC_PNG: &[u8] = b"\x89PNG\r\n\x1A\n";
const MAGIC_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF];
const MAGIC_GIF87: &[u8] = b"GIF87a";
const MAGIC_GIF89: &[u8] = b"GIF89a";
const MAGIC_PDF: &[u8] = b"%PDF-";
const MAGIC_WASM: &[u8] = b"\x00asm";
const MAGIC_GZIP: &[u8] = &[0x1F, 0x8B];
const MAGIC_ZSTD: &[u8] = &[0x28, 0xB5, 0x2F, 0xFD];
const MAGIC_XZ: &[u8] = &[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00];
const MAGIC_BZIP2: &[u8] = b"BZh";
const MAGIC_SQLITE: &[u8] = b"SQLite format 3\0";
const MAGIC_DEX: &[u8] = b"dex\n";
const MAGIC_LUAC: &[u8] = b"\x1BLua";
const MAGIC_SHEBANG: &[u8] = b"#!";
const MAGIC_MACHO_32_BE: &[u8] = &[0xFE, 0xED, 0xFA, 0xCE];
const MAGIC_MACHO_32_LE: &[u8] = &[0xCE, 0xFA, 0xED, 0xFE];
const MAGIC_MACHO_64_BE: &[u8] = &[0xFE, 0xED, 0xFA, 0xCF];
const MAGIC_MACHO_64_LE: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE];
const MAGIC_CAFEBABE: &[u8] = &[0xCA, 0xFE, 0xBA, 0xBE];
const MAGIC_FAT_64: &[u8] = &[0xCA, 0xFE, 0xBA, 0xBF];

const PREFIX_SIGNATURES: &[(&[u8], &str, &str)] = &[
    (MAGIC_ELF, "ELF", "application/x-elf"),
    (MAGIC_MACHO_64_LE, "Mach-O 64-bit (LE)", "application/x-mach-binary"),
    (MAGIC_MACHO_64_BE, "Mach-O 64-bit (BE)", "application/x-mach-binary"),
    (MAGIC_MACHO_32_LE, "Mach-O 32-bit (LE)", "application/x-mach-binary"),
    (MAGIC_MACHO_32_BE, "Mach-O 32-bit (BE)", "application/x-mach-binary"),
    (MAGIC_FAT_64, "Mach-O Universal 64", "application/x-mach-binary"),
    (MAGIC_AR, "Unix ar archive", "application/x-archive"),
    (MAGIC_SQLITE, "SQLite 3 database", "application/vnd.sqlite3"),
    (MAGIC_PNG, "PNG image", "image/png"),
    (MAGIC_PDF, "PDF document", "application/pdf"),
    (MAGIC_WASM, "WebAssembly module", "application/wasm"),
    (MAGIC_ZIP, "ZIP archive", "application/zip"),
    (MAGIC_ZIP_EMPTY, "ZIP archive (empty)", "application/zip"),
    (MAGIC_ZSTD, "Zstandard archive", "application/zstd"),
    (MAGIC_XZ, "XZ archive", "application/x-xz"),
    (MAGIC_GZIP, "Gzip archive", "application/gzip"),
    (MAGIC_BZIP2, "Bzip2 archive", "application/x-bzip2"),
    (MAGIC_JPEG, "JPEG image", "image/jpeg"),
    (MAGIC_GIF89, "GIF image", "image/gif"),
    (MAGIC_GIF87, "GIF image", "image/gif"),
    (MAGIC_DEX, "Android DEX", "application/vnd.android.dex"),
    (MAGIC_LUAC, "Lua bytecode", "application/x-lua-bytecode"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MagicDetection {
    pub format: &'static str,
    pub mime: &'static str,
}

/// Detects binary container, archive, media, or text format from slice prefix bytes.
pub fn detect_magic(bytes: &[u8]) -> MagicDetection {
    if bytes.is_empty() {
        return MagicDetection {
            format: "Empty",
            mime: "application/x-empty",
        };
    }
    if let Some(det) = detect_cafebabe(bytes) {
        return det;
    }
    if bytes.starts_with(MAGIC_PE_MZ) && looks_like_pe(bytes) {
        return MagicDetection {
            format: "PE/COFF",
            mime: "application/vnd.microsoft.portable-executable",
        };
    }
    for &(sig, format, mime) in PREFIX_SIGNATURES {
        if bytes.starts_with(sig) {
            return MagicDetection { format, mime };
        }
    }
    if has_tar_ustar(bytes) {
        return MagicDetection {
            format: "POSIX tar archive",
            mime: "application/x-tar",
        };
    }
    if bytes.starts_with(MAGIC_PE_MZ) {
        return MagicDetection {
            format: "DOS MZ executable",
            mime: "application/x-dosexec",
        };
    }
    classify_text_or_binary(bytes)
}

fn detect_cafebabe(bytes: &[u8]) -> Option<MagicDetection> {
    const NFAT_OFF: usize = 4;
    const NFAT_END: usize = 8;
    const JAVA_MAJOR_OFF: usize = 6;
    if !bytes.starts_with(MAGIC_CAFEBABE) || bytes.len() < MIN_CAFEBABE_LEN {
        return None;
    }
    let nfat_arr: [u8; U32_LEN] = bytes.get(NFAT_OFF..NFAT_END)?.try_into().ok()?;
    let nfat_arch = u32::from_be_bytes(nfat_arr);
    if (1..=MAX_FAT_ARCH_COUNT).contains(&nfat_arch) {
        return Some(MagicDetection {
            format: "Mach-O Universal",
            mime: "application/x-mach-binary",
        });
    }
    let major_arr: [u8; 2] = bytes.get(JAVA_MAJOR_OFF..NFAT_END)?.try_into().ok()?;
    let java_major = u16::from_be_bytes(major_arr);
    if java_major >= MIN_JAVA_MAJOR_VERSION {
        return Some(MagicDetection {
            format: "Java class",
            mime: "application/java-vm",
        });
    }
    Some(MagicDetection {
        format: "Mach-O/Java (0xCAFEBABE)",
        mime: "application/octet-stream",
    })
}

fn looks_like_pe(bytes: &[u8]) -> bool {
    const PE_PTR_OFFSET: usize = 0x3C;
    if bytes.len() < PE_PTR_OFFSET + U32_LEN {
        return false;
    }
    let Ok(arr) = <[u8; U32_LEN]>::try_from(&bytes[PE_PTR_OFFSET..PE_PTR_OFFSET + U32_LEN]) else {
        return false;
    };
    let e_lfanew = u32::from_le_bytes(arr) as usize;
    bytes
        .get(e_lfanew..e_lfanew.saturating_add(U32_LEN))
        .is_some_and(|sig| sig == b"PE\0\0")
}

fn has_tar_ustar(bytes: &[u8]) -> bool {
    bytes
        .get(TAR_USTAR_OFFSET..TAR_USTAR_OFFSET + TAR_USTAR_LEN)
        .is_some_and(|s| s == b"ustar")
}

fn classify_text_or_binary(bytes: &[u8]) -> MagicDetection {
    if bytes.starts_with(MAGIC_SHEBANG) {
        return MagicDetection {
            format: "Script (shebang)",
            mime: "text/x-script",
        };
    }
    let sample = &bytes[..bytes.len().min(TEXT_SNIFF_LIMIT)];
    if sample.contains(&0) {
        return MagicDetection {
            format: "Binary data",
            mime: "application/octet-stream",
        };
    }
    if let Some(valid_utf8) = decode_utf8_prefix(sample) {
        let mut total_chars = 0usize;
        let mut printable_chars = 0usize;
        for ch in valid_utf8.chars() {
            total_chars += 1;
            if !ch.is_control() || matches!(ch, '\n' | '\r' | '\t') {
                printable_chars += 1;
            }
        }
        if total_chars > 0
            && printable_chars.saturating_mul(MIN_TEXT_RATIO_DEN)
                >= total_chars.saturating_mul(MIN_TEXT_RATIO_NUM)
        {
            return MagicDetection {
                format: "UTF-8/ASCII text",
                mime: "text/plain",
            };
        }
        return MagicDetection {
            format: "Binary data",
            mime: "application/octet-stream",
        };
    }
    let printable = sample
        .iter()
        .filter(|&&b| {
            (ASCII_PRINTABLE_MIN..=ASCII_PRINTABLE_MAX).contains(&b)
                || matches!(b, b'\n' | b'\r' | b'\t')
        })
        .count();
    if printable.saturating_mul(MIN_TEXT_RATIO_DEN) >= sample.len().saturating_mul(MIN_TEXT_RATIO_NUM) {
        return MagicDetection {
            format: "UTF-8/ASCII text",
            mime: "text/plain",
        };
    }
    MagicDetection {
        format: "Binary data",
        mime: "application/octet-stream",
    }
}

fn decode_utf8_prefix(sample: &[u8]) -> Option<&str> {
    match std::str::from_utf8(sample) {
        Ok(s) => Some(s),
        Err(err) if err.error_len().is_none() && err.valid_up_to() > 0 => {
            std::str::from_utf8(&sample[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_magic_detection_disambiguates_cafebabe_and_common_formats() {
        assert_eq!(detect_magic(b"").format, "Empty");
        assert_eq!(detect_magic(b"\x7FELF\x02\x01").format, "ELF");
        assert_eq!(detect_magic(b"\x89PNG\r\n\x1A\nrest").format, "PNG image");
        assert_eq!(detect_magic(b"SQLite format 3\0data").format, "SQLite 3 database");
        assert_eq!(detect_magic(b"PK\x03\x04zip").format, "ZIP archive");
        assert_eq!(detect_magic(b"\x00asm\x01\x00\x00\x00").format, "WebAssembly module");

        assert_eq!(
            detect_magic(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2]).format,
            "Mach-O Universal"
        );
        assert_eq!(
            detect_magic(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 65]).format,
            "Java class"
        );

        // Pure C0 control bytes (ESC) must be Binary, NOT UTF-8 text
        let ctrl_blob = vec![0x1Bu8; 512];
        assert_eq!(detect_magic(&ctrl_blob).format, "Binary data");

        // Multi-byte UTF-8 CJK straddling byte 512 must still classify as text
        let cjk = "日本語テスト".repeat(40);
        assert_eq!(detect_magic(cjk.as_bytes()).format, "UTF-8/ASCII text");
    }
}
