//! Single-source-of-truth text sanitization, TOON v4.4 scalar quoting, and offset/size
//! parsing shared across the `hexing_unit` host and all dynamic plugins.

const RADIX_HEX: u32 = 16;
const RADIX_DECIMAL: u32 = 10;
const UNIT_KB: u128 = 1024;
const UNIT_MB: u128 = 1024 * 1024;
const UNIT_GB: u128 = 1024 * 1024 * 1024;
const UNIT_TB: u128 = 1024 * 1024 * 1024 * 1024;

/// Returns `true` for Unicode Bidi control characters (including Trojan Source `U+202E`),
/// Unicode line/paragraph separators (`U+2028`/`U+2029`), soft hyphens, zero-width
/// joiners/spaces, BOM markers, and invisible Unicode Tag characters (`U+E0000..=U+E007F`)
/// that can spoof terminals or smuggle invisible text in MCP responses.
pub fn is_bidi_or_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Replaces all ASCII/Unicode control characters (C0, DEL, C1 including 8-bit CSI `U+009B`)
/// and Bidi/zero-width/tag spoofers with `'.'` so untrusted binary strings are terminal-safe.
pub fn sanitize_terminal_text(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_control() || is_bidi_or_zero_width(ch) {
                '.'
            } else {
                ch
            }
        })
        .collect()
}

/// Sanitizes a single character for single-line TUI/TOON display: collapses tabs and line
/// breaks (`\t`, `\r`, `\n`, `U+2028`, `U+2029`) to `' '`, and replaces other control/Bidi/tag
/// characters with `'.'`.
pub fn sanitize_single_line_text(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if matches!(ch, '\t' | '\r' | '\n' | '\u{2028}' | '\u{2029}') {
                ' '
            } else if ch.is_control() || is_bidi_or_zero_width(ch) {
                '.'
            } else {
                ch
            }
        })
        .collect()
}

/// Strictly parses a non-negative byte offset or size supporting decimal (`4096`),
/// hexadecimal (`0x1000`, `0XFF`), and binary/decimal unit suffixes (`B`, `K`/`KB`/`KiB`,
/// `M`/`MB`/`MiB`, `G`/`GB`/`GiB`, `T`/`TB`/`TiB`).
pub fn parse_offset_or_size(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("offset/size string cannot be empty".to_string());
    }
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(format!("signed value '{}' is not allowed", trimmed));
    }

    let cleaned = trimmed.replace('_', "");
    if let Some(hex_digits) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        if hex_digits.is_empty() || !hex_digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("invalid hexadecimal offset '{}'", trimmed));
        }
        return u64::from_str_radix(hex_digits, RADIX_HEX)
            .map_err(|_| format!("hexadecimal value '{}' overflows u64", trimmed));
    }

    let split_idx = cleaned
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(cleaned.len());
    let num_part = &cleaned[..split_idx];
    let unit_part = cleaned[split_idx..].trim().to_ascii_uppercase();
    if num_part.is_empty() {
        return Err(format!("invalid offset/size '{}'", trimmed));
    }
    let base = u128::from_str_radix(num_part, RADIX_DECIMAL)
        .map_err(|_| format!("invalid integer '{}'", trimmed))?;
    let mult = parse_unit_multiplier(&unit_part, trimmed)?;
    let total = base
        .checked_mul(mult)
        .ok_or_else(|| format!("value '{}' overflows u64", trimmed))?;
    u64::try_from(total).map_err(|_| format!("value '{}' overflows u64", trimmed))
}

fn parse_unit_multiplier(unit_upper: &str, raw_input: &str) -> Result<u128, String> {
    match unit_upper {
        "" | "B" => Ok(1),
        "K" | "KB" | "KIB" => Ok(UNIT_KB),
        "M" | "MB" | "MIB" => Ok(UNIT_MB),
        "G" | "GB" | "GIB" => Ok(UNIT_GB),
        "T" | "TB" | "TIB" => Ok(UNIT_TB),
        _ => Err(format!("unknown size unit '{}' in '{}'", unit_upper, raw_input)),
    }
}

/// Encodes a string cell for tab-delimited TOON v4.4 output, collapsing whitespace safely
/// before control scrubbing and quoting whenever required by the TOON specification.
pub fn encode_toon_scalar(raw: &str) -> String {
    let clean = sanitize_single_line_text(raw);
    let needs_quote = clean.is_empty()
        || clean.starts_with(char::is_whitespace)
        || clean.ends_with(char::is_whitespace)
        || clean.starts_with('-')
        || matches!(clean.as_str(), "true" | "false" | "null")
        || clean.parse::<f64>().is_ok()
        || clean.chars().any(|c| {
            matches!(c, ':' | '"' | '\\' | '[' | ']' | '{' | '}' | ',')
        });
    if !needs_quote {
        return clean;
    }
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('"');
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_terminal_text_strips_controls_bidi_and_tags() {
        let input = "ok\x1b[31m\x00\u{009b}A\u{202e}evil\u{061c}\u{2028}\u{E0041}🚀";
        let out = sanitize_terminal_text(input);
        assert!(!out.contains('\x1b'));
        assert!(!out.contains('\0'));
        assert!(!out.contains('\u{009b}'));
        assert!(!out.contains('\u{202e}'));
        assert!(!out.contains('\u{061c}'));
        assert!(!out.contains('\u{2028}'));
        assert!(!out.contains('\u{E0041}'));
        assert!(out.contains("ok"));
        assert!(out.contains("🚀"));
    }

    #[test]
    fn test_encode_toon_scalar_preserves_collapsed_whitespace_and_quotes_unicode_ws() {
        assert_eq!(encode_toon_scalar("hello\tworld\n2"), "hello world 2");
        assert_eq!(encode_toon_scalar("\tfoo"), "\" foo\"");
        assert_eq!(encode_toon_scalar("\u{00A0}nbsp"), "\"\u{00A0}nbsp\"");
        assert_eq!(encode_toon_scalar("PIE:on"), "\"PIE:on\"");
    }

    #[test]
    fn test_parse_offset_or_size_variants() {
        assert_eq!(parse_offset_or_size("0").unwrap(), 0);
        assert_eq!(parse_offset_or_size("0x10_00").unwrap(), 4096);
        assert_eq!(parse_offset_or_size("4KiB").unwrap(), 4096);
        assert_eq!(parse_offset_or_size("2MB").unwrap(), 2 * 1024 * 1024);
        assert!(parse_offset_or_size("-1").is_err());
        assert!(parse_offset_or_size("+5").is_err());
        assert!(parse_offset_or_size("0x").is_err());
        assert!(parse_offset_or_size("10ZB").is_err());
    }
}
