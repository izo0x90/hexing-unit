//! Gap-free O(N) sliding-window Shannon entropy analysis and XOR-masked crypto constant scanner.

use hexing_plugin_sdk::ByteSource;
use serde::Serialize;

pub const DEFAULT_ENTROPY_WINDOW: usize = 1024;
pub const MIN_ENTROPY_WINDOW: usize = 64;
pub const MAX_ENTROPY_WINDOW: usize = 65536;
pub const DEFAULT_MAX_WINDOWS: usize = 32;
const ENTROPY_STREAM_TARGET_CHUNK: usize = 65536;
const ENTROPY_STREAM_CAP_BYTES: u64 = 16 * 1024 * 1024;
const CRYPTO_MAX_SIG_LEN: usize = 20;
pub const MAX_ENTROPY_WINDOWS: usize = 512;
pub const DEFAULT_ANOMALY_THRESHOLD: f64 = 7.2;
pub const MAX_ENTROPY_VALUE: f64 = 8.0;
pub const MAX_CRYPTO_HITS: usize = 64;
pub const MAX_ANOMALY_REGIONS: usize = 128;

const BYTE_HISTOGRAM_LEN: usize = 256;
const ROUND_SCALE: f64 = 10_000.0;
const CLASS_PLAINTEXT_MAX: f64 = 5.0;
const CLASS_STRUCTURED_MAX: f64 = 6.2;
const CLASS_CODE_MAX: f64 = 7.2;
const SIG_XOR_MASK: u8 = 0x5A;
const CRC32_ANCHOR_OFFSET: usize = 4;

// XOR-masked (with SIG_XOR_MASK = 0x5A) so inspecting this plugin's own `.so` never self-triggers.
const AES_SBOX_MASKED: &[u8] = &[
    0x63 ^ 0x5A, 0x7C ^ 0x5A, 0x77 ^ 0x5A, 0x7B ^ 0x5A, 0xF2 ^ 0x5A, 0x6B ^ 0x5A,
    0x6F ^ 0x5A, 0xC5 ^ 0x5A, 0x30 ^ 0x5A, 0x01 ^ 0x5A, 0x67 ^ 0x5A, 0x2B ^ 0x5A,
    0xFE ^ 0x5A, 0xD7 ^ 0x5A, 0xAB ^ 0x5A, 0x76 ^ 0x5A,
];
const AES_INV_SBOX_MASKED: &[u8] = &[
    0x52 ^ 0x5A, 0x09 ^ 0x5A, 0x6A ^ 0x5A, 0xD5 ^ 0x5A, 0x30 ^ 0x5A, 0x36 ^ 0x5A,
    0xA5 ^ 0x5A, 0x38 ^ 0x5A, 0xBF ^ 0x5A, 0x40 ^ 0x5A, 0xA3 ^ 0x5A, 0x9E ^ 0x5A,
    0x81 ^ 0x5A, 0xF3 ^ 0x5A, 0xD7 ^ 0x5A, 0xFB ^ 0x5A,
];
const SHA256_K_BE_MASKED: &[u8] = &[
    0x42 ^ 0x5A, 0x8A ^ 0x5A, 0x2F ^ 0x5A, 0x98 ^ 0x5A, 0x71 ^ 0x5A, 0x37 ^ 0x5A,
    0x44 ^ 0x5A, 0x91 ^ 0x5A, 0xB5 ^ 0x5A, 0xC0 ^ 0x5A, 0xFB ^ 0x5A, 0xCF ^ 0x5A,
    0xE9 ^ 0x5A, 0xB5 ^ 0x5A, 0xDB ^ 0x5A, 0xA5 ^ 0x5A,
];
const SHA256_K_LE_MASKED: &[u8] = &[
    0x98 ^ 0x5A, 0x2F ^ 0x5A, 0x8A ^ 0x5A, 0x42 ^ 0x5A, 0x91 ^ 0x5A, 0x44 ^ 0x5A,
    0x37 ^ 0x5A, 0x71 ^ 0x5A, 0xCF ^ 0x5A, 0xFB ^ 0x5A, 0xC0 ^ 0x5A, 0xB5 ^ 0x5A,
    0xA5 ^ 0x5A, 0xDB ^ 0x5A, 0xB5 ^ 0x5A, 0xE9 ^ 0x5A,
];
const SHA256_IV_BE_MASKED: &[u8] = &[
    0x6A ^ 0x5A, 0x09 ^ 0x5A, 0xE6 ^ 0x5A, 0x67 ^ 0x5A, 0xBB ^ 0x5A, 0x67 ^ 0x5A,
    0xAE ^ 0x5A, 0x85 ^ 0x5A, 0x3C ^ 0x5A, 0x6E ^ 0x5A, 0xF3 ^ 0x5A, 0x72 ^ 0x5A,
    0xA5 ^ 0x5A, 0x4F ^ 0x5A, 0xF5 ^ 0x5A, 0x3A ^ 0x5A,
];
const SHA256_IV_LE_MASKED: &[u8] = &[
    0x67 ^ 0x5A, 0xE6 ^ 0x5A, 0x09 ^ 0x5A, 0x6A ^ 0x5A, 0x85 ^ 0x5A, 0xAE ^ 0x5A,
    0x67 ^ 0x5A, 0xBB ^ 0x5A, 0x72 ^ 0x5A, 0xF3 ^ 0x5A, 0x6E ^ 0x5A, 0x3C ^ 0x5A,
    0x3A ^ 0x5A, 0xF5 ^ 0x5A, 0x4F ^ 0x5A, 0xA5 ^ 0x5A,
];
const SHA1_IV_BE_MASKED: &[u8] = &[
    0x67 ^ 0x5A, 0x45 ^ 0x5A, 0x23 ^ 0x5A, 0x01 ^ 0x5A, 0xEF ^ 0x5A, 0xCD ^ 0x5A,
    0xAB ^ 0x5A, 0x89 ^ 0x5A, 0x98 ^ 0x5A, 0xBA ^ 0x5A, 0xDC ^ 0x5A, 0xFE ^ 0x5A,
    0x10 ^ 0x5A, 0x32 ^ 0x5A, 0x54 ^ 0x5A, 0x76 ^ 0x5A, 0xC3 ^ 0x5A, 0xD2 ^ 0x5A,
    0xE1 ^ 0x5A, 0xF0 ^ 0x5A,
];
const SHA1_IV_LE_MASKED: &[u8] = &[
    0x01 ^ 0x5A, 0x23 ^ 0x5A, 0x45 ^ 0x5A, 0x67 ^ 0x5A, 0x89 ^ 0x5A, 0xAB ^ 0x5A,
    0xCD ^ 0x5A, 0xEF ^ 0x5A, 0xFE ^ 0x5A, 0xDC ^ 0x5A, 0xBA ^ 0x5A, 0x98 ^ 0x5A,
    0x76 ^ 0x5A, 0x54 ^ 0x5A, 0x32 ^ 0x5A, 0x10 ^ 0x5A, 0xF0 ^ 0x5A, 0xE1 ^ 0x5A,
    0xD2 ^ 0x5A, 0xC3 ^ 0x5A,
];
const MD5_IV_BE_MASKED: &[u8] = &[
    0x67 ^ 0x5A, 0x45 ^ 0x5A, 0x23 ^ 0x5A, 0x01 ^ 0x5A, 0xEF ^ 0x5A, 0xCD ^ 0x5A,
    0xAB ^ 0x5A, 0x89 ^ 0x5A, 0x98 ^ 0x5A, 0xBA ^ 0x5A, 0xDC ^ 0x5A, 0xFE ^ 0x5A,
    0x10 ^ 0x5A, 0x32 ^ 0x5A, 0x54 ^ 0x5A, 0x76 ^ 0x5A,
];
const MD5_IV_LE_MASKED: &[u8] = &[
    0x01 ^ 0x5A, 0x23 ^ 0x5A, 0x45 ^ 0x5A, 0x67 ^ 0x5A, 0x89 ^ 0x5A, 0xAB ^ 0x5A,
    0xCD ^ 0x5A, 0xEF ^ 0x5A, 0xFE ^ 0x5A, 0xDC ^ 0x5A, 0xBA ^ 0x5A, 0x98 ^ 0x5A,
    0x76 ^ 0x5A, 0x54 ^ 0x5A, 0x32 ^ 0x5A, 0x10 ^ 0x5A,
];
const CHACHA20_SIGMA_MASKED: &[u8] = &[
    b'e' ^ 0x5A, b'x' ^ 0x5A, b'p' ^ 0x5A, b'a' ^ 0x5A, b'n' ^ 0x5A, b'd' ^ 0x5A,
    b' ' ^ 0x5A, b'3' ^ 0x5A, b'2' ^ 0x5A, b'-' ^ 0x5A, b'b' ^ 0x5A, b'y' ^ 0x5A,
    b't' ^ 0x5A, b'e' ^ 0x5A, b' ' ^ 0x5A, b'k' ^ 0x5A,
];
const CHACHA20_TAU_MASKED: &[u8] = &[
    b'e' ^ 0x5A, b'x' ^ 0x5A, b'p' ^ 0x5A, b'a' ^ 0x5A, b'n' ^ 0x5A, b'd' ^ 0x5A,
    b' ' ^ 0x5A, b'1' ^ 0x5A, b'6' ^ 0x5A, b'-' ^ 0x5A, b'b' ^ 0x5A, b'y' ^ 0x5A,
    b't' ^ 0x5A, b'e' ^ 0x5A, b' ' ^ 0x5A, b'k' ^ 0x5A,
];
const CRC32_IEEE_LE_MASKED: &[u8] = &[
    0x5A, 0x5A, 0x5A, 0x5A, 0x96 ^ 0x5A, 0x30 ^ 0x5A,
    0x07 ^ 0x5A, 0x77 ^ 0x5A, 0x2C ^ 0x5A, 0x61 ^ 0x5A, 0x0E ^ 0x5A, 0xEE ^ 0x5A,
    0xBA ^ 0x5A, 0x51 ^ 0x5A, 0x09 ^ 0x5A, 0x99 ^ 0x5A,
];
const CRC32_IEEE_BE_MASKED: &[u8] = &[
    0x5A, 0x5A, 0x5A, 0x5A, 0x77 ^ 0x5A, 0x07 ^ 0x5A,
    0x30 ^ 0x5A, 0x96 ^ 0x5A, 0xEE ^ 0x5A, 0x0E ^ 0x5A, 0x61 ^ 0x5A, 0x2C ^ 0x5A,
    0x99 ^ 0x5A, 0x09 ^ 0x5A, 0x51 ^ 0x5A, 0xBA ^ 0x5A,
];

struct CryptoSig {
    name: &'static str,
    kind: &'static str,
    anchor_offset: usize,
    masked: &'static [u8],
}

// CRC32 signatures anchor on byte +4 (0x96 / 0x77) so 0x00 is NEVER in the trigger table
// and zero-filled padding buffers skip straight past at memory bandwidth.
const CRYPTO_SIGNATURES: &[CryptoSig] = &[
    CryptoSig { name: "AES_SBOX", kind: "crypto", anchor_offset: 0, masked: AES_SBOX_MASKED },
    CryptoSig { name: "AES_INV_SBOX", kind: "crypto", anchor_offset: 0, masked: AES_INV_SBOX_MASKED },
    CryptoSig { name: "SHA256_K_BE", kind: "crypto", anchor_offset: 0, masked: SHA256_K_BE_MASKED },
    CryptoSig { name: "SHA256_K_LE", kind: "crypto", anchor_offset: 0, masked: SHA256_K_LE_MASKED },
    CryptoSig { name: "SHA256_IV_BE", kind: "crypto", anchor_offset: 0, masked: SHA256_IV_BE_MASKED },
    CryptoSig { name: "SHA256_IV_LE", kind: "crypto", anchor_offset: 0, masked: SHA256_IV_LE_MASKED },
    CryptoSig { name: "SHA1_IV_BE", kind: "crypto", anchor_offset: 0, masked: SHA1_IV_BE_MASKED },
    CryptoSig { name: "SHA1_IV_LE", kind: "crypto", anchor_offset: 0, masked: SHA1_IV_LE_MASKED },
    CryptoSig { name: "MD5_IV_BE", kind: "crypto", anchor_offset: 0, masked: MD5_IV_BE_MASKED },
    CryptoSig { name: "MD5_IV_LE", kind: "crypto", anchor_offset: 0, masked: MD5_IV_LE_MASKED },
    CryptoSig { name: "CHACHA20_SIGMA", kind: "crypto", anchor_offset: 0, masked: CHACHA20_SIGMA_MASKED },
    CryptoSig { name: "CHACHA20_TAU", kind: "crypto", anchor_offset: 0, masked: CHACHA20_TAU_MASKED },
    CryptoSig { name: "CRC32_IEEE_LE", kind: "checksum", anchor_offset: CRC32_ANCHOR_OFFSET, masked: CRC32_IEEE_LE_MASKED },
    CryptoSig { name: "CRC32_IEEE_BE", kind: "checksum", anchor_offset: CRC32_ANCHOR_OFFSET, masked: CRC32_IEEE_BE_MASKED },
];

#[derive(Debug, Clone, Serialize)]
pub struct EntropyWindow {
    pub offset: String,
    pub len: usize,
    pub entropy: f64,
    pub flag: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntropyAnomaly {
    pub start: String,
    pub end: String,
    pub len: u64,
    pub max_entropy: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CryptoHit {
    pub name: &'static str,
    pub kind: &'static str,
    pub offset: String,
    pub matched_len: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntropyReport {
    pub slice_offset: String,
    pub slice_bytes: usize,
    pub file_size: u64,
    pub overall_entropy: f64,
    pub classification: &'static str,
    pub window_size: usize,
    pub total_blocks_scanned: usize,
    pub high_entropy_blocks: usize,
    pub anomalies_truncated: bool,
    pub crypto_hits_truncated: bool,
    pub anomalies: Vec<EntropyAnomaly>,
    pub windows: Vec<EntropyWindow>,
    pub crypto_constants: Vec<CryptoHit>,
}

/// Computes normalized Shannon entropy in `[0.0, 8.0]`, rounded to 4 decimal places.
pub fn shannon_entropy(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u64; BYTE_HISTOGRAM_LEN];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    entropy_from_histogram(&counts, bytes.len())
}

pub(crate) fn entropy_from_histogram_raw(counts: &[u64; BYTE_HISTOGRAM_LEN], byte_len: usize) -> f64 {
    entropy_from_histogram(counts, byte_len)
}

fn entropy_from_histogram(counts: &[u64; BYTE_HISTOGRAM_LEN], byte_len: usize) -> f64 {
    if byte_len == 0 {
        return 0.0;
    }
    let total = byte_len as f64;
    let mut entropy = 0.0f64;
    for &c in counts {
        if c > 0 {
            let p = (c as f64) / total;
            entropy -= p * p.log2();
        }
    }
    normalize_entropy(entropy)
}

pub fn normalize_entropy(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0.0;
    }
    let clamped = raw.min(MAX_ENTROPY_VALUE);
    let rounded = (clamped * ROUND_SCALE).round() / ROUND_SCALE;
    if rounded == 0.0 { 0.0 } else { rounded }
}

pub fn classify_entropy(entropy: f64, byte_len: usize) -> &'static str {
    if byte_len == 0 {
        return "empty";
    }
    if entropy < CLASS_PLAINTEXT_MAX {
        "plaintext_or_sparse"
    } else if entropy < CLASS_STRUCTURED_MAX {
        "structured_data"
    } else if entropy < CLASS_CODE_MAX {
        "machine_code"
    } else {
        "compressed_or_encrypted"
    }
}

struct EntropyScanState {
    overall_counts: [u64; BYTE_HISTOGRAM_LEN],
    high_blocks: usize,
    open_anomaly: Option<(u64, u64, f64)>,
    anomalies: Vec<EntropyAnomaly>,
    anomalies_truncated: bool,
}

impl EntropyScanState {
    fn new() -> Self {
        Self {
            overall_counts: [0u64; BYTE_HISTOGRAM_LEN],
            high_blocks: 0,
            open_anomaly: None,
            anomalies: Vec::new(),
            anomalies_truncated: false,
        }
    }
}

/// Scans 100% of `bytes` in a single pass of contiguous `window_size` blocks (zero blind spots),
/// accumulating the overall byte histogram while coalescing high-entropy anomalies and peak-aggregating
/// into `<= max_windows`.
pub fn analyze_entropy(
    bytes: &[u8],
    base_offset: u64,
    window_size: usize,
    max_windows: usize,
    anomaly_threshold: f64,
) -> EntropyReport {
    let win_size = window_size.clamp(MIN_ENTROPY_WINDOW, MAX_ENTROPY_WINDOW);
    let max_win = max_windows.clamp(1, MAX_ENTROPY_WINDOWS);
    let threshold = if anomaly_threshold.is_finite() {
        anomaly_threshold.clamp(0.0, MAX_ENTROPY_VALUE)
    } else {
        DEFAULT_ANOMALY_THRESHOLD
    };
    let (crypto_constants, crypto_hits_truncated) = scan_crypto_constants(bytes, base_offset);

    if bytes.is_empty() {
        return empty_entropy_report(base_offset, win_size, crypto_constants, crypto_hits_truncated);
    }

    let total_blocks = bytes.len().div_ceil(win_size);
    let blocks_per_bucket = total_blocks.div_ceil(max_win).max(1);
    let mut windows = Vec::with_capacity(total_blocks.min(max_win));
    let mut state = EntropyScanState::new();

    for bucket_idx in 0..total_blocks.div_ceil(blocks_per_bucket) {
        let start_block = bucket_idx.saturating_mul(blocks_per_bucket);
        let end_block = start_block.saturating_add(blocks_per_bucket).min(total_blocks);
        if let Some(win) = scan_bucket_blocks(
            bytes,
            base_offset,
            win_size,
            start_block,
            end_block,
            threshold,
            &mut state,
        ) {
            windows.push(win);
        }
    }
    flush_open_anomaly(&mut state);

    let overall = entropy_from_histogram(&state.overall_counts, bytes.len());
    let classification = classify_entropy(overall, bytes.len());

    EntropyReport {
        slice_offset: format!("0x{:x}", base_offset),
        slice_bytes: bytes.len(),
        file_size: bytes.len() as u64,
        overall_entropy: overall,
        classification,
        window_size: win_size,
        total_blocks_scanned: total_blocks,
        high_entropy_blocks: state.high_blocks,
        anomalies_truncated: state.anomalies_truncated,
        crypto_hits_truncated,
        anomalies: state.anomalies,
        windows,
        crypto_constants,
    }
}

fn empty_entropy_report(
    base_offset: u64,
    win_size: usize,
    crypto_constants: Vec<CryptoHit>,
    crypto_hits_truncated: bool,
) -> EntropyReport {
    EntropyReport {
        slice_offset: format!("0x{:x}", base_offset),
        slice_bytes: 0,
        file_size: 0,
        overall_entropy: 0.0,
        classification: "empty",
        window_size: win_size,
        total_blocks_scanned: 0,
        high_entropy_blocks: 0,
        anomalies_truncated: false,
        crypto_hits_truncated,
        anomalies: Vec::new(),
        windows: Vec::new(),
        crypto_constants,
    }
}

fn scan_bucket_blocks(
    bytes: &[u8],
    base_offset: u64,
    win_size: usize,
    start_block: usize,
    end_block: usize,
    threshold: f64,
    state: &mut EntropyScanState,
) -> Option<EntropyWindow> {
    let mut best: Option<(u64, usize, f64)> = None;
    for blk in start_block..end_block {
        let rel_start = blk.saturating_mul(win_size);
        let rel_end = rel_start.saturating_add(win_size).min(bytes.len());
        let slice = &bytes[rel_start..rel_end];
        let h = block_entropy_and_accumulate(slice, &mut state.overall_counts);
        let abs_start = base_offset.saturating_add(rel_start as u64);
        let abs_end = base_offset.saturating_add(rel_end as u64);
        if h >= threshold {
            state.high_blocks = state.high_blocks.saturating_add(1);
            extend_or_open_anomaly(&mut state.open_anomaly, abs_start, abs_end, h);
        } else {
            flush_open_anomaly(state);
        }
        if best.is_none_or(|(_, _, prev_h)| h > prev_h) {
            best = Some((abs_start, slice.len(), h));
        }
    }
    best.map(|(off, len, h)| EntropyWindow {
        offset: format!("0x{:x}", off),
        len,
        entropy: h,
        flag: if h >= threshold { "high" } else { "normal" },
    })
}

fn block_entropy_and_accumulate(
    slice: &[u8],
    overall_counts: &mut [u64; BYTE_HISTOGRAM_LEN],
) -> f64 {
    let mut block_counts = [0u64; BYTE_HISTOGRAM_LEN];
    for &b in slice {
        block_counts[b as usize] += 1;
    }
    for (dst, &src) in overall_counts.iter_mut().zip(block_counts.iter()) {
        *dst += src;
    }
    entropy_from_histogram(&block_counts, slice.len())
}

fn extend_or_open_anomaly(
    open_anomaly: &mut Option<(u64, u64, f64)>,
    abs_start: u64,
    abs_end: u64,
    h: f64,
) {
    if let Some((_, cur_end, cur_max)) = open_anomaly {
        *cur_end = abs_end;
        if h > *cur_max {
            *cur_max = h;
        }
    } else {
        *open_anomaly = Some((abs_start, abs_end, h));
    }
}

fn flush_open_anomaly(state: &mut EntropyScanState) {
    if let Some((start, end, max_h)) = state.open_anomaly.take() {
        if state.anomalies.len() < MAX_ANOMALY_REGIONS {
            state.anomalies.push(EntropyAnomaly {
                start: format!("0x{:x}", start),
                end: format!("0x{:x}", end),
                len: end.saturating_sub(start),
                max_entropy: max_h,
            });
        } else {
            state.anomalies_truncated = true;
        }
    }
}

fn build_anchor_bitmask_table() -> [u16; BYTE_HISTOGRAM_LEN] {
    let mut table = [0u16; BYTE_HISTOGRAM_LEN];
    for (idx, sig) in CRYPTO_SIGNATURES.iter().enumerate() {
        if let Some(&masked_anchor) = sig.masked.get(sig.anchor_offset) {
            let plain_anchor = (masked_anchor ^ SIG_XOR_MASK) as usize;
            table[plain_anchor] |= 1u16 << idx;
        }
    }
    table
}

/// Streaming gap-free Shannon entropy & cross-chunk crypto constant scan over [`ByteSource`].
pub fn analyze_entropy_from_source(
    source: ByteSource<'_>,
    fallback_bytes: &[u8],
    base_offset: u64,
    window_size: usize,
    max_windows: usize,
    anomaly_threshold: f64,
) -> EntropyReport {
    let file_size = if source.is_available() {
        source.total_len()
    } else {
        fallback_bytes.len() as u64
    };
    if !source.is_available() || source.is_explicit_range() {
        let mut rep = analyze_entropy(
            fallback_bytes,
            base_offset,
            window_size,
            max_windows,
            anomaly_threshold,
        );
        rep.file_size = file_size;
        return rep;
    }
    stream_entropy_source(
        source,
        file_size,
        base_offset,
        window_size,
        max_windows,
        anomaly_threshold,
        ENTROPY_STREAM_CAP_BYTES,
    )
}

pub fn analyze_entropy_from_source_capped(
    source: ByteSource<'_>,
    fallback_bytes: &[u8],
    base_offset: u64,
    window_size: usize,
    max_windows: usize,
    anomaly_threshold: f64,
    scan_cap_bytes: u64,
) -> EntropyReport {
    let file_size = if source.is_available() {
        source.total_len()
    } else {
        fallback_bytes.len() as u64
    };
    if !source.is_available() || source.is_explicit_range() {
        let mut rep = analyze_entropy(
            fallback_bytes,
            base_offset,
            window_size,
            max_windows,
            anomaly_threshold,
        );
        rep.file_size = file_size;
        return rep;
    }
    stream_entropy_source(
        source,
        file_size,
        base_offset,
        window_size,
        max_windows,
        anomaly_threshold,
        scan_cap_bytes,
    )
}

struct StreamEntropyCtx {
    win_size: usize,
    blocks_per_bucket: usize,
    threshold: f64,
    anchor_masks: [u16; BYTE_HISTOGRAM_LEN],
    state: EntropyScanState,
    windows: Vec<EntropyWindow>,
    cur_bucket_idx: usize,
    cur_bucket_best: Option<(u64, usize, f64)>,
    total_blocks_seen: usize,
    bytes_scanned: usize,
    crypto_hits: Vec<CryptoHit>,
    crypto_truncated: bool,
    last_match_end_abs: u64,
    crypto_carry: Vec<u8>,
}

impl StreamEntropyCtx {
    fn feed_block(&mut self, abs_start: u64, slice: &[u8]) {
        let blk_idx = self.total_blocks_seen;
        self.total_blocks_seen = self.total_blocks_seen.saturating_add(1);
        self.bytes_scanned = self.bytes_scanned.saturating_add(slice.len());
        let h = block_entropy_and_accumulate(slice, &mut self.state.overall_counts);
        let abs_end = abs_start.saturating_add(slice.len() as u64);
        if h >= self.threshold {
            self.state.high_blocks = self.state.high_blocks.saturating_add(1);
            extend_or_open_anomaly(&mut self.state.open_anomaly, abs_start, abs_end, h);
        } else {
            flush_open_anomaly(&mut self.state);
        }
        let bucket = blk_idx / self.blocks_per_bucket;
        if bucket != self.cur_bucket_idx {
            self.flush_bucket();
            self.cur_bucket_idx = bucket;
        }
        if self.cur_bucket_best.is_none_or(|(_, _, prev_h)| h > prev_h) {
            self.cur_bucket_best = Some((abs_start, slice.len(), h));
        }
    }

    fn flush_bucket(&mut self) {
        if let Some((off, len, h)) = self.cur_bucket_best.take() {
            self.windows.push(EntropyWindow {
                offset: format!("0x{:x}", off),
                len,
                entropy: h,
                flag: if h >= self.threshold { "high" } else { "normal" },
            });
        }
    }

    fn feed_crypto_chunk(&mut self, chunk_abs_start: u64, data: &[u8], is_final: bool) {
        let carry_len = self.crypto_carry.len();
        let buf_abs_start = chunk_abs_start.saturating_sub(carry_len as u64);
        self.crypto_carry.extend_from_slice(data);
        let holdback = if is_final { 0 } else { CRYPTO_MAX_SIG_LEN.saturating_sub(1) };
        let scan_end = self.crypto_carry.len().saturating_sub(holdback);
        scan_crypto_window(
            &self.crypto_carry,
            buf_abs_start,
            scan_end,
            &self.anchor_masks,
            &mut self.last_match_end_abs,
            &mut self.crypto_hits,
            &mut self.crypto_truncated,
        );
        if is_final {
            self.crypto_carry.clear();
        } else if self.crypto_carry.len() > holdback {
            let drain_to = self.crypto_carry.len().saturating_sub(holdback);
            self.crypto_carry.drain(..drain_to);
        }
    }
}

fn scan_crypto_window(
    buf: &[u8],
    buf_abs_start: u64,
    max_start_exclusive: usize,
    anchor_masks: &[u16; BYTE_HISTOGRAM_LEN],
    last_match_end_abs: &mut u64,
    hits: &mut Vec<CryptoHit>,
    truncated: &mut bool,
) {
    let mut i = 0usize;
    while i < buf.len() {
        let sig_mask = anchor_masks[buf[i] as usize];
        if sig_mask == 0 {
            i += 1;
            continue;
        }
        let min_local = usize::try_from(last_match_end_abs.saturating_sub(buf_abs_start))
            .unwrap_or(usize::MAX);
        if let Some((name, kind, start, len)) = match_signature_mask_at(buf, i, sig_mask, min_local)
        {
            if start >= max_start_exclusive {
                break;
            }
            let hit_abs = buf_abs_start.saturating_add(start as u64);
            if hits.len() >= MAX_CRYPTO_HITS {
                *truncated = true;
                break;
            }
            hits.push(CryptoHit {
                name,
                kind,
                offset: format!("0x{:x}", hit_abs),
                matched_len: len,
            });
            *last_match_end_abs = hit_abs.saturating_add(len as u64);
            i = start.saturating_add(len);
        } else {
            i += 1;
        }
    }
}

impl StreamEntropyCtx {
    fn new(
        win_size: usize,
        blocks_per_bucket: usize,
        threshold: f64,
        win_cap: usize,
        chunk_len: usize,
    ) -> Self {
        Self {
            win_size,
            blocks_per_bucket,
            threshold,
            anchor_masks: build_anchor_bitmask_table(),
            state: EntropyScanState::new(),
            windows: Vec::with_capacity(win_cap),
            cur_bucket_idx: 0,
            cur_bucket_best: None,
            total_blocks_seen: 0,
            bytes_scanned: 0,
            crypto_hits: Vec::new(),
            crypto_truncated: false,
            last_match_end_abs: 0,
            crypto_carry: Vec::with_capacity(chunk_len.saturating_add(CRYPTO_MAX_SIG_LEN)),
        }
    }

    fn into_report(mut self, base_offset: u64, file_size: u64, end_pos: u64) -> EntropyReport {
        if !self.crypto_carry.is_empty() {
            self.feed_crypto_chunk(end_pos, &[], true);
        }
        self.flush_bucket();
        flush_open_anomaly(&mut self.state);
        let overall = entropy_from_histogram(&self.state.overall_counts, self.bytes_scanned);
        let classification = classify_entropy(overall, self.bytes_scanned);
        EntropyReport {
            slice_offset: format!("0x{:x}", base_offset),
            slice_bytes: self.bytes_scanned,
            file_size,
            overall_entropy: overall,
            classification,
            window_size: self.win_size,
            total_blocks_scanned: self.total_blocks_seen,
            high_entropy_blocks: self.state.high_blocks,
            anomalies_truncated: self.state.anomalies_truncated,
            crypto_hits_truncated: self.crypto_truncated,
            anomalies: self.state.anomalies,
            windows: self.windows,
            crypto_constants: self.crypto_hits,
        }
    }
}

fn read_up_to_entropy(source: ByteSource<'_>, mut offset: u64, dst: &mut [u8]) -> usize {
    let mut filled = 0usize;
    while filled < dst.len() {
        match source.read_at(offset, &mut dst[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                filled = filled.saturating_add(n);
                offset = offset.saturating_add(n as u64);
            }
        }
    }
    filled
}

fn stream_entropy_source(
    source: ByteSource<'_>,
    file_size: u64,
    base_offset: u64,
    window_size: usize,
    max_windows: usize,
    anomaly_threshold: f64,
    scan_cap_bytes: u64,
) -> EntropyReport {
    let win_size = window_size.clamp(MIN_ENTROPY_WINDOW, MAX_ENTROPY_WINDOW);
    let max_win = max_windows.clamp(1, MAX_ENTROPY_WINDOWS);
    let threshold = if anomaly_threshold.is_finite() {
        anomaly_threshold.clamp(0.0, MAX_ENTROPY_VALUE)
    } else {
        DEFAULT_ANOMALY_THRESHOLD
    };
    let planned_len = file_size
        .saturating_sub(base_offset)
        .min(scan_cap_bytes.min(ENTROPY_STREAM_CAP_BYTES));
    if planned_len == 0 {
        let mut rep = empty_entropy_report(base_offset, win_size, Vec::new(), false);
        rep.file_size = file_size;
        return rep;
    }
    let planned_blocks = usize::try_from(planned_len.div_ceil(win_size as u64)).unwrap_or(usize::MAX);
    let blocks_per_bucket = planned_blocks.div_ceil(max_win).max(1);
    let chunk_len = (ENTROPY_STREAM_TARGET_CHUNK / win_size).max(1) * win_size;
    let mut buf = vec![0u8; chunk_len];
    let mut ctx = StreamEntropyCtx::new(
        win_size,
        blocks_per_bucket,
        threshold,
        planned_blocks.min(max_win),
        chunk_len,
    );
    let mut pos = base_offset;
    let end_limit = base_offset.saturating_add(planned_len);
    while pos < end_limit {
        let want = usize::try_from(end_limit.saturating_sub(pos))
            .unwrap_or(chunk_len)
            .min(chunk_len);
        let n = read_up_to_entropy(source, pos, &mut buf[..want]);
        if n == 0 {
            break;
        }
        let is_final = pos.saturating_add(n as u64) >= end_limit;
        ctx.feed_crypto_chunk(pos, &buf[..n], is_final);
        let mut rel = 0usize;
        while rel < n {
            let blk_end = rel.saturating_add(ctx.win_size).min(n);
            ctx.feed_block(pos.saturating_add(rel as u64), &buf[rel..blk_end]);
            rel = blk_end;
        }
        pos = pos.saturating_add(n as u64);
    }
    ctx.into_report(base_offset, file_size, pos)
}

/// O(N) bitmask-filtered anchor scan for known cryptographic tables and IV constants.
pub fn scan_crypto_constants(bytes: &[u8], base_offset: u64) -> (Vec<CryptoHit>, bool) {
    if bytes.is_empty() {
        return (Vec::new(), false);
    }
    let anchor_masks = build_anchor_bitmask_table();
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut last_match_end = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let sig_mask = anchor_masks[bytes[i] as usize];
        if sig_mask == 0 {
            i += 1;
            continue;
        }
        if let Some((name, kind, start, len)) =
            match_signature_mask_at(bytes, i, sig_mask, last_match_end)
        {
            if hits.len() >= MAX_CRYPTO_HITS {
                truncated = true;
                break;
            }
            hits.push(CryptoHit {
                name,
                kind,
                offset: format!("0x{:x}", base_offset.saturating_add(start as u64)),
                matched_len: len,
            });
            last_match_end = start.saturating_add(len);
            i = last_match_end;
        } else {
            i += 1;
        }
    }
    (hits, truncated)
}

fn match_signature_mask_at(
    bytes: &[u8],
    pos: usize,
    mut mask: u16,
    min_start: usize,
) -> Option<(&'static str, &'static str, usize, usize)> {
    while mask != 0 {
        let sig_idx = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let sig = &CRYPTO_SIGNATURES[sig_idx];
        let Some(start) = pos.checked_sub(sig.anchor_offset) else {
            continue;
        };
        if start < min_start || bytes.len().saturating_sub(start) < sig.masked.len() {
            continue;
        }
        let matches = bytes[start..start + sig.masked.len()]
            .iter()
            .zip(sig.masked.iter())
            .all(|(&b, &m)| (b ^ SIG_XOR_MASK) == m);
        if matches {
            return Some((sig.name, sig.kind, start, sig.masked.len()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_entropy_edge_cases_and_peak_detection_without_blind_spots() {
        let empty = analyze_entropy(&[], 0, 1024, 128, 7.2);
        assert_eq!(empty.overall_entropy, 0.0);
        assert_eq!(empty.classification, "empty");
        assert!(!empty.anomalies_truncated);
        assert!(empty.windows.is_empty());

        let zeros = vec![0u8; 32];
        let small = analyze_entropy(&zeros, 0, 1024, 128, 7.2);
        assert_eq!(small.overall_entropy, 0.0);
        assert_eq!(small.windows.len(), 1);
        assert_eq!(small.windows[0].len, 32);

        let mut buf = vec![0u8; 32768];
        for (idx, slot) in buf[15104..15360].iter_mut().enumerate() {
            *slot = idx as u8;
        }
        let report = analyze_entropy(&buf, 0, 256, 4, 7.2);
        assert_eq!(report.high_entropy_blocks, 1);
        assert_eq!(report.anomalies.len(), 1);
        assert_eq!(report.anomalies[0].start, "0x3b00");
        assert_eq!(report.overall_entropy, shannon_entropy(&buf));
        assert!(report.windows.iter().any(|w| w.flag == "high"));
    }

    #[test]
    fn test_crypto_scanner_detects_aes_chacha_sha1_crc32_and_skips_zero_anchor() {
        let anchor_table = build_anchor_bitmask_table();
        assert_eq!(anchor_table[0], 0, "0x00 must never trigger crypto scan");

        let mut buf = vec![0u8; 4096];
        buf[0x40..0x50].copy_from_slice(&[
            0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5,
            0x30, 0x01, 0x67, 0x2B, 0xFE, 0xD7, 0xAB, 0x76,
        ]);
        buf[0x200..0x210].copy_from_slice(b"expand 32-byte k");
        buf[0x300..0x314].copy_from_slice(&[
            0x67, 0x45, 0x23, 0x01, 0xEF, 0xCD, 0xAB, 0x89,
            0x98, 0xBA, 0xDC, 0xFE, 0x10, 0x32, 0x54, 0x76,
            0xC3, 0xD2, 0xE1, 0xF0,
        ]);
        // CRC32_IEEE_LE anchored at +4 must still report exact start offset 0x400
        buf[0x400..0x410].copy_from_slice(&[
            0x00, 0x00, 0x00, 0x00, 0x96, 0x30, 0x07, 0x77,
            0x2C, 0x61, 0x0E, 0xEE, 0xBA, 0x51, 0x09, 0x99,
        ]);

        let (hits, truncated) = scan_crypto_constants(&buf, 0);
        assert!(!truncated);
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].name, "AES_SBOX");
        assert_eq!(hits[0].offset, "0x40");
        assert_eq!(hits[1].name, "CHACHA20_SIGMA");
        assert_eq!(hits[2].name, "SHA1_IV_BE");
        assert_eq!(hits[3].name, "CRC32_IEEE_LE");
        assert_eq!(hits[3].offset, "0x400");

        let repeated = b"expand 32-byte k".repeat(200);
        let (capped, was_trunc) = scan_crypto_constants(&repeated, 0);
        assert_eq!(capped.len(), MAX_CRYPTO_HITS);
        assert!(was_trunc);
    }

    #[test]
    fn test_anomalies_truncated_flag_set_past_cap() {
        // Alternating 64B zero block and 64B high-entropy block, 140 times (> MAX_ANOMALY_REGIONS = 128)
        let mut buf = Vec::with_capacity(140 * 128);
        for _ in 0..140 {
            buf.extend_from_slice(&[0u8; 64]);
            for i in 0..64u8 {
                buf.push(i.wrapping_mul(3));
            }
        }
        let report = analyze_entropy(&buf, 0, 64, 128, 5.5);
        assert_eq!(report.anomalies.len(), MAX_ANOMALY_REGIONS);
        assert!(report.anomalies_truncated);
    }
}
