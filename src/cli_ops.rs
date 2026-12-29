//! Streaming CLI `search`, `context`, and `diff` command implementations and formatters.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::backing::{BackingConfig, BackingReadHandle, FileBacking};
use crate::buffered_file::is_bidi_or_zero_width;
use crate::cli::{
    format_hex_spaced, parse_cli_offset, CliError, ContextArgs, DiffArgs, OutputFormat, SearchArgs,
};
use crate::config::{
    CLI_ADDR_HEX_DIGITS_32, CLI_ADDR_HEX_DIGITS_64, CLI_BATCH_LIMIT, CLI_HEADER_INIT_CAP,
    CLI_ROW_ESTIMATE_BYTES, DEFAULT_DIFF_CHUNK_BYTES, DEFAULT_DIFF_PREVIEW_BYTES,
    DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES,
};
use crate::diff_stream::{stream_diff_handles, DiffBudget, DiffRun, DiffStopReason};
use crate::hex_pattern::CompiledSearchMatcher;
use crate::search::{ParsedSearchQuery, QueryMode, SearchQueryOptions};
use crate::search_context::{
    extract_match_context_from_handle, printable_ascii_preview, read_context_from_handle,
    validate_read_context_bounds, ContextReadResult, MAX_CLI_BUFFERED_CONTEXT_BYTES,
    MAX_SEARCH_CONTEXT_BYTES,
};
use crate::search_stream::{
    stream_search_compiled_range, SearchBudget, SearchDirection, SearchScratch,
};
use crate::toon::{encode_hex_lower, ToonWriter};

const CONTEXT_HEX_ROW_WIDTH: usize = 16;
const CONTEXT_TOON_BYTES_PER_RAW: usize = 3;

#[derive(Debug, Clone)]
struct CliSearchHit {
    file: String,
    offset: u64,
    len: usize,
    preview: String,
    ctx_start: Option<u64>,
    ctx_hex: Option<String>,
    ctx_ascii: Option<String>,
}

struct SearchSummary {
    hits: Vec<CliSearchHit>,
    match_count: usize,
    bytes_scanned: u64,
    buffered_context_bytes: usize,
    truncated: bool,
}

struct SearchRunSpec<'a> {
    matcher: &'a CompiledSearchMatcher,
    hex_mode: bool,
    offset: u64,
    max_len: Option<u64>,
    max_matches: usize,
    context_bytes: usize,
    format: OutputFormat,
    multi_file: bool,
    backing_config: &'a BackingConfig,
}

fn sanitize_match_preview(raw: &str, hex_mode: bool) -> String {
    raw.chars()
        .map(|ch| {
            if hex_mode {
                if ch.is_ascii_graphic() || ch == ' ' {
                    ch
                } else {
                    '.'
                }
            } else if ch == '\u{FFFD}' || ch.is_control() || is_bidi_or_zero_width(ch) {
                '.'
            } else {
                ch
            }
        })
        .collect()
}

fn write_human_hit(
    out: &mut impl Write,
    multi_file: bool,
    display_file: &str,
    offset: u64,
    len: usize,
    preview: &str,
    hex_mode: bool,
    ctx: Option<(u64, &[u8])>,
) -> Result<(), CliError> {
    let safe_preview = sanitize_match_preview(preview, hex_mode);
    if multi_file {
        writeln!(out, "{}:0x{:x} ({}B): {}", display_file, offset, len, safe_preview)?;
    } else {
        writeln!(out, "0x{:x} ({}B): {}", offset, len, safe_preview)?;
    }
    if let Some((ctx_start, bytes)) = ctx {
        writeln!(
            out,
            "  ctx [0x{:x}+{}B]: {} | {}",
            ctx_start,
            bytes.len(),
            encode_hex_lower(bytes),
            printable_ascii_preview(bytes),
        )?;
    }
    Ok(())
}

fn next_search_batch_limit(max_matches: usize, match_count: usize) -> Option<usize> {
    if max_matches == 0 {
        return Some(CLI_BATCH_LIMIT);
    }
    let rem = max_matches.saturating_sub(match_count);
    (rem > 0).then_some(rem)
}

fn build_cli_search_budget(batch_limit: usize) -> SearchBudget {
    SearchBudget {
        max_matches: batch_limit,
        max_scan_bytes: 0,
        timeout_ms: 0,
        chunk_bytes: DEFAULT_STREAM_CHUNK_BYTES,
        overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
        include_preview: true,
    }
}

fn search_single_file(
    file_path: &Path,
    spec: &SearchRunSpec<'_>,
    summary: &mut SearchSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let backing = FileBacking::open(file_path, spec.backing_config)?;
    let mut handle = backing.read_handle();
    let file_size = handle.file_size();
    if spec.offset >= file_size {
        return Ok(());
    }
    let range_bound = spec.max_len.map(|l| spec.offset.saturating_add(l).min(file_size));
    let cancel = AtomicBool::new(false);
    let mut cursor = spec.offset;
    let mut ctx_scratch = Vec::new();
    let mut search_scratch = SearchScratch::new();
    let display = file_path.to_string_lossy().into_owned();

    loop {
        let Some(batch_limit) = next_search_batch_limit(spec.max_matches, summary.match_count)
        else {
            summary.truncated = true;
            break;
        };
        let res = stream_search_compiled_range(
            &mut handle,
            file_path,
            spec.matcher,
            cursor,
            range_bound,
            SearchDirection::Forward,
            build_cli_search_budget(batch_limit),
            None,
            &cancel,
            Some(&mut search_scratch),
            None,
        )?;
        summary.bytes_scanned = summary.bytes_scanned.saturating_add(res.bytes_scanned);
        if process_search_batch(&handle, &display, &res.matches, res.done, spec, &mut ctx_scratch, summary, out)?
            || res.done
        {
            break;
        }
        if spec.max_matches > 0 && summary.match_count >= spec.max_matches {
            summary.truncated = true;
            break;
        }
        match res.next_offset {
            Some(next) if next > cursor => cursor = next,
            _ => break,
        }
    }
    Ok(())
}

fn buffer_structured_hit(
    handle: &BackingReadHandle,
    display_file: &str,
    m: &crate::buffered_file::GrepMatch,
    hex_mode: bool,
    context_bytes: usize,
    ctx_scratch: &mut Vec<u8>,
    summary: &mut SearchSummary,
) -> Result<bool, CliError> {
    let (ctx_start, ctx_hex, ctx_ascii, ctx_alloc) = if context_bytes > 0 {
        let ctx = extract_match_context_from_handle(handle, m.start, m.end, context_bytes, ctx_scratch)?;
        let hex = encode_hex_lower(&ctx.bytes);
        let ascii = printable_ascii_preview(&ctx.bytes);
        let alloc = hex.len().saturating_add(ascii.len());
        (Some(ctx.ctx_start), Some(hex), Some(ascii), alloc)
    } else {
        (None, None, None, 0)
    };
    let hit_mem = std::mem::size_of::<CliSearchHit>()
        .saturating_add(display_file.len())
        .saturating_add(m.preview.len())
        .saturating_add(ctx_alloc);
    let next_buf = summary.buffered_context_bytes.saturating_add(hit_mem);
    if next_buf > MAX_CLI_BUFFERED_CONTEXT_BYTES {
        summary.truncated = true;
        return Ok(true);
    }
    if summary.hits.try_reserve(1).is_err() {
        summary.truncated = true;
        return Ok(true);
    }
    summary.buffered_context_bytes = next_buf;
    summary.hits.push(CliSearchHit {
        file: display_file.to_string(),
        offset: m.start,
        len: m.end.saturating_sub(m.start) as usize,
        preview: sanitize_match_preview(&m.preview, hex_mode),
        ctx_start,
        ctx_hex,
        ctx_ascii,
    });
    summary.match_count = summary.match_count.saturating_add(1);
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn process_search_batch(
    handle: &BackingReadHandle,
    display_file: &str,
    matches: &[crate::buffered_file::GrepMatch],
    done: bool,
    spec: &SearchRunSpec<'_>,
    ctx_scratch: &mut Vec<u8>,
    summary: &mut SearchSummary,
    out: &mut impl Write,
) -> Result<bool, CliError> {
    for (idx, m) in matches.iter().enumerate() {
        if spec.format == OutputFormat::Human {
            let ctx = if spec.context_bytes > 0 {
                Some(extract_match_context_from_handle(
                    handle,
                    m.start,
                    m.end,
                    spec.context_bytes,
                    ctx_scratch,
                )?)
            } else {
                None
            };
            write_human_hit(
                out,
                spec.multi_file,
                display_file,
                m.start,
                m.end.saturating_sub(m.start) as usize,
                &m.preview,
                spec.hex_mode,
                ctx.as_ref().map(|c| (c.ctx_start, c.bytes.as_slice())),
            )?;
            summary.match_count = summary.match_count.saturating_add(1);
        } else if buffer_structured_hit(
            handle,
            display_file,
            m,
            spec.hex_mode,
            spec.context_bytes,
            ctx_scratch,
            summary,
        )? {
            return Ok(true);
        }

        if spec.max_matches > 0 && summary.match_count >= spec.max_matches {
            summary.truncated = !done || idx.saturating_add(1) < matches.len();
            return Ok(true);
        }
    }
    Ok(false)
}

fn write_search_toon_rows(w: &mut ToonWriter<'_>, with_ctx: bool, hits: &[CliSearchHit]) {
    if hits.is_empty() {
        w.write_empty_array_field("matches");
        return;
    }
    if with_ctx {
        w.write_table_header(
            "matches",
            hits.len(),
            &["file", "offset", "len", "preview", "ctx_start", "ctx_hex", "ctx_ascii"],
        );
    } else {
        w.write_table_header("matches", hits.len(), &["file", "offset", "len", "preview"]);
    }
    for hit in hits {
        w.push_raw("  ");
        w.write_cell_str(&hit.file);
        w.push_char('\t');
        w.write_hex_u64(hit.offset);
        w.push_char('\t');
        w.write_u64(hit.len as u64);
        w.push_char('\t');
        w.write_cell_str(&hit.preview);
        if with_ctx {
            w.push_char('\t');
            match hit.ctx_start {
                Some(cs) => w.write_hex_u64(cs),
                None => w.push_raw("null"),
            }
            w.push_char('\t');
            w.write_cell_str(hit.ctx_hex.as_deref().unwrap_or(""));
            w.push_char('\t');
            w.write_cell_str(hit.ctx_ascii.as_deref().unwrap_or(""));
        }
        w.push_char('\n');
    }
}

fn write_search_toon(
    args: &SearchArgs,
    summary: &SearchSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let cap = summary
        .hits
        .len()
        .saturating_mul(CLI_ROW_ESTIMATE_BYTES)
        .saturating_add(CLI_HEADER_INIT_CAP);
    let mut buf = String::with_capacity(cap);
    {
        let mut w = ToonWriter::new(&mut buf);
        w.write_field_str("pattern", &args.pattern);
        w.write_field_u64("match_count", summary.hits.len() as u64);
        w.write_field_u64("bytes_scanned", summary.bytes_scanned);
        w.write_field_bool("truncated", summary.truncated);
        let with_ctx = args.context_bytes > 0;
        if with_ctx {
            w.write_field_u64("context_bytes", args.context_bytes as u64);
        }
        write_search_toon_rows(&mut w, with_ctx, &summary.hits);
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_search_json(
    args: &SearchArgs,
    summary: &SearchSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let with_ctx = args.context_bytes > 0;
    let matches_json: Vec<serde_json::Value> = summary
        .hits
        .iter()
        .map(|h| {
            let mut m = serde_json::Map::new();
            m.insert("file".to_string(), serde_json::Value::from(h.file.clone()));
            m.insert("offset".to_string(), serde_json::Value::from(h.offset));
            m.insert("len".to_string(), serde_json::Value::from(h.len));
            m.insert("preview".to_string(), serde_json::Value::from(h.preview.clone()));
            if with_ctx {
                m.insert("ctx_start".to_string(), serde_json::Value::from(h.ctx_start));
                m.insert("ctx_hex".to_string(), serde_json::Value::from(h.ctx_hex.clone()));
                m.insert("ctx_ascii".to_string(), serde_json::Value::from(h.ctx_ascii.clone()));
            }
            serde_json::Value::Object(m)
        })
        .collect();
    let mut obj = serde_json::Map::new();
    obj.insert("pattern".to_string(), serde_json::Value::from(args.pattern.clone()));
    obj.insert("match_count".to_string(), serde_json::Value::from(summary.hits.len()));
    obj.insert("bytes_scanned".to_string(), serde_json::Value::from(summary.bytes_scanned));
    obj.insert("truncated".to_string(), serde_json::Value::from(summary.truncated));
    if with_ctx {
        obj.insert("context_bytes".to_string(), serde_json::Value::from(args.context_bytes));
    }
    obj.insert("matches".to_string(), serde_json::Value::Array(matches_json));
    writeln!(out, "{}", serde_json::Value::Object(obj))?;
    Ok(())
}

fn compile_cli_search_matcher(args: &SearchArgs) -> Result<CompiledSearchMatcher, CliError> {
    let query_opts = SearchQueryOptions {
        mode: if args.hex { QueryMode::Hex } else { QueryMode::Text },
        literal: args.literal,
        case_insensitive: args.ignore_case.then_some(true),
    };
    let parsed = ParsedSearchQuery::parse_with_options(&args.pattern, query_opts)
        .map_err(|e| CliError::usage(e.to_string()))?;
    parsed
        .matcher
        .ok_or_else(|| CliError::usage("search pattern cannot be empty"))
}

/// Runs streaming regex/literal/masked-hex search across one or more files.
/// Returns exit code `0` if any match was found, `1` if zero matches, or `Err` (exit `2`).
pub fn run_search_command(
    args: &SearchArgs,
    backing_config: &BackingConfig,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    if args.context_bytes > MAX_SEARCH_CONTEXT_BYTES {
        return Err(CliError::usage(format!(
            "invalid --context-bytes {}: must be between 0 and {}",
            args.context_bytes, MAX_SEARCH_CONTEXT_BYTES
        )));
    }
    let offset = parse_cli_offset("--offset", &args.offset)?;
    let max_len = match args.length.as_deref() {
        Some(raw) => Some(parse_cli_offset("--length", raw)?),
        None => None,
    };
    let matcher = compile_cli_search_matcher(args)?;
    let spec = SearchRunSpec {
        matcher: &matcher,
        hex_mode: args.hex,
        offset,
        max_len,
        max_matches: args.max_matches,
        context_bytes: args.context_bytes,
        format: args.format,
        multi_file: args.files.len() > 1,
        backing_config,
    };
    let mut summary = SearchSummary {
        hits: Vec::new(),
        match_count: 0,
        bytes_scanned: 0,
        buffered_context_bytes: 0,
        truncated: false,
    };
    for file_path in &args.files {
        if args.max_matches > 0 && summary.match_count >= args.max_matches {
            summary.truncated = true;
            break;
        }
        if summary.truncated && args.format != OutputFormat::Human {
            break;
        }
        search_single_file(file_path, &spec, &mut summary, out)?;
    }

    match args.format {
        OutputFormat::Human => {}
        OutputFormat::Toon => write_search_toon(args, &summary, out)?,
        OutputFormat::Json => write_search_json(args, &summary, out)?,
    }
    out.flush()?;
    Ok(if summary.match_count == 0 { 1 } else { 0 })
}

fn write_context_hex_rows(
    ctx: &ContextReadResult,
    combined: &[u8],
    out: &mut impl Write,
) -> Result<(), CliError> {
    let addr_digits = if ctx.window_end.max(ctx.anchor_offset) > u32::MAX as u64 {
        CLI_ADDR_HEX_DIGITS_64
    } else {
        CLI_ADDR_HEX_DIGITS_32
    };
    let mut pos = 0usize;
    while pos < combined.len() {
        let row_addr = ctx.window_start.saturating_add(pos as u64);
        let row_end_idx = (pos + CONTEXT_HEX_ROW_WIDTH).min(combined.len());
        let row = &combined[pos..row_end_idx];
        let row_end_addr = row_addr.saturating_add(row.len() as u64);
        let marker = if ctx.anchor_offset >= row_addr && ctx.anchor_offset < row_end_addr {
            ">"
        } else {
            " "
        };
        let hex_part = format_hex_spaced(row, CONTEXT_HEX_ROW_WIDTH);
        let ascii_part = printable_ascii_preview(row);
        writeln!(
            out,
            "{} {:0addr_w$x}  {}  |{}|",
            marker,
            row_addr,
            hex_part,
            ascii_part,
            addr_w = addr_digits
        )?;
        pos = row_end_idx;
    }
    if ctx.anchor_offset >= ctx.window_end {
        writeln!(
            out,
            "> {:0addr_w$x}  (anchor at window end)",
            ctx.anchor_offset,
            addr_w = addr_digits
        )?;
    }
    Ok(())
}

fn write_context_human(ctx: &ContextReadResult, out: &mut impl Write) -> Result<(), CliError> {
    let total_len = ctx.before_bytes.len().saturating_add(ctx.after_bytes.len());
    let bof_tag = if ctx.bof { ", BOF" } else { "" };
    let eof_tag = if ctx.eof { ", EOF" } else { "" };
    let stale_tag = if ctx.stale { ", STALE" } else { "" };
    writeln!(
        out,
        "Context anchor=0x{:x} window=[0x{:x}..0x{:x}) ({}B: {}B before, {}B after; file_size={}B{}{}{})",
        ctx.anchor_offset,
        ctx.window_start,
        ctx.window_end,
        total_len,
        ctx.before_bytes.len(),
        ctx.after_bytes.len(),
        ctx.file_size,
        bof_tag,
        eof_tag,
        stale_tag,
    )?;
    if total_len == 0 {
        if ctx.anchor_offset > ctx.file_size {
            writeln!(
                out,
                "  (anchor 0x{:x} is beyond EOF 0x{:x})",
                ctx.anchor_offset, ctx.file_size
            )?;
        } else {
            writeln!(out, "  (empty context window)")?;
        }
        return Ok(());
    }
    let mut combined = Vec::new();
    combined.try_reserve_exact(total_len).map_err(|_| {
        CliError::runtime(format!(
            "failed to allocate {} bytes for context display",
            total_len
        ))
    })?;
    combined.extend_from_slice(&ctx.before_bytes);
    combined.extend_from_slice(&ctx.after_bytes);
    write_context_hex_rows(ctx, &combined, out)
}

fn write_context_toon(
    args: &ContextArgs,
    ctx: &ContextReadResult,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let total_len = ctx.before_bytes.len().saturating_add(ctx.after_bytes.len());
    let before_hex = encode_hex_lower(&ctx.before_bytes);
    let before_ascii = printable_ascii_preview(&ctx.before_bytes);
    let after_hex = encode_hex_lower(&ctx.after_bytes);
    let after_ascii = printable_ascii_preview(&ctx.after_bytes);
    let mut buf = String::with_capacity(
        total_len
            .saturating_mul(CONTEXT_TOON_BYTES_PER_RAW)
            .saturating_add(CLI_HEADER_INIT_CAP),
    );
    {
        let mut w = ToonWriter::new(&mut buf);
        w.write_field_str("file", &args.file.to_string_lossy());
        w.write_field_u64("anchor_offset", ctx.anchor_offset);
        w.write_field_u64("window_start", ctx.window_start);
        w.write_field_u64("window_end", ctx.window_end);
        w.write_field_u64("length", total_len as u64);
        w.write_field_u64("before_len", ctx.before_bytes.len() as u64);
        w.write_field_u64("after_len", ctx.after_bytes.len() as u64);
        w.write_field_u64("file_size", ctx.file_size);
        w.write_field_bool("bof", ctx.bof);
        w.write_field_bool("eof", ctx.eof);
        w.write_field_bool("stale", ctx.stale);
        w.write_field_str("before_hex", &before_hex);
        w.write_field_str("before_ascii", &before_ascii);
        w.write_field_str("after_hex", &after_hex);
        w.write_field_str("after_ascii", &after_ascii);
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_context_json(
    args: &ContextArgs,
    ctx: &ContextReadResult,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let total_len = ctx.before_bytes.len().saturating_add(ctx.after_bytes.len());
    let obj = serde_json::json!({
        "file": args.file.to_string_lossy(),
        "anchor_offset": ctx.anchor_offset,
        "window_start": ctx.window_start,
        "window_end": ctx.window_end,
        "length": total_len,
        "before_len": ctx.before_bytes.len(),
        "after_len": ctx.after_bytes.len(),
        "file_size": ctx.file_size,
        "bof": ctx.bof,
        "eof": ctx.eof,
        "stale": ctx.stale,
        "before_hex": encode_hex_lower(&ctx.before_bytes),
        "before_ascii": printable_ascii_preview(&ctx.before_bytes),
        "after_hex": encode_hex_lower(&ctx.after_bytes),
        "after_ascii": printable_ascii_preview(&ctx.after_bytes),
    });
    writeln!(out, "{}", obj)?;
    Ok(())
}

/// Reads a bounded context window `[offset - before, offset + after)` from `args.file`.
pub fn run_context_command(
    args: &ContextArgs,
    backing_config: &BackingConfig,
    max_read_bytes: usize,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let offset = parse_cli_offset("--offset", &args.offset)?;
    let before = parse_cli_offset("--before", &args.before)?;
    let after = parse_cli_offset("--after", &args.after)?;
    validate_read_context_bounds(before, after, max_read_bytes)
        .map_err(|e| CliError::usage(e.to_string()))?;

    let backing = FileBacking::open(&args.file, backing_config)?;
    let mut handle = backing.read_handle();
    let ctx = read_context_from_handle(&mut handle, offset, before, after, max_read_bytes)?;

    match args.format {
        OutputFormat::Human => write_context_human(&ctx, out)?,
        OutputFormat::Toon => write_context_toon(args, &ctx, out)?,
        OutputFormat::Json => write_context_json(args, &ctx, out)?,
    }
    out.flush()?;
    Ok(0)
}

struct DiffSummary {
    diffs: Vec<DiffRun>,
    bytes_compared: u64,
    file_size_a: u64,
    file_size_b: u64,
    tail_a_bytes: u64,
    tail_b_bytes: u64,
    done: bool,
    equal: bool,
    stop_reason: DiffStopReason,
}

fn coalesce_diff_runs(all_diffs: &mut Vec<DiffRun>, incoming: Vec<DiffRun>) {
    for run in incoming {
        if let Some(last) = all_diffs.last_mut() {
            if last.offset_a.saturating_add(last.len) == run.offset_a
                && last.offset_b.saturating_add(last.len) == run.offset_b
            {
                last.len = last.len.saturating_add(run.len);
                continue;
            }
        }
        all_diffs.push(run);
    }
}

fn next_diff_batch_limit(max_diffs: usize, current_count: usize) -> Option<usize> {
    if max_diffs == 0 {
        return Some(CLI_BATCH_LIMIT);
    }
    let rem = max_diffs.saturating_sub(current_count);
    (rem > 0).then_some(rem)
}

fn execute_diff_loop(
    handle_a: &mut BackingReadHandle,
    handle_b: &mut BackingReadHandle,
    start_a: u64,
    start_b: u64,
    max_len: Option<u64>,
    max_diffs: usize,
) -> Result<DiffSummary, CliError> {
    let cancel = AtomicBool::new(false);
    let (mut cur_a, mut cur_b, mut remaining_len) = (start_a, start_b, max_len);
    let mut all_diffs = Vec::new();
    let (mut total_compared, mut tail_a_bytes, mut tail_b_bytes) = (0u64, 0u64, 0u64);
    let mut done = false;
    let mut stop_reason;

    loop {
        let Some(batch_limit) = next_diff_batch_limit(max_diffs, all_diffs.len()) else {
            stop_reason = DiffStopReason::DiffLimit;
            break;
        };
        let budget = DiffBudget {
            max_diffs: batch_limit,
            max_scan_bytes: 0,
            timeout_ms: 0,
            chunk_bytes: DEFAULT_DIFF_CHUNK_BYTES,
            preview_bytes: DEFAULT_DIFF_PREVIEW_BYTES,
        };
        let res = stream_diff_handles(
            handle_a, cur_a, remaining_len, handle_b, cur_b, remaining_len, budget, &cancel, None,
        )?;
        total_compared = total_compared.saturating_add(res.bytes_compared);
        coalesce_diff_runs(&mut all_diffs, res.diffs);
        tail_a_bytes = res.tail_a_bytes;
        tail_b_bytes = res.tail_b_bytes;
        stop_reason = res.stop_reason;
        remaining_len = remaining_len.map(|r| r.saturating_sub(res.bytes_compared));

        if res.done || (max_diffs > 0 && all_diffs.len() >= max_diffs) {
            done = res.done;
            if !done {
                stop_reason = DiffStopReason::DiffLimit;
            }
            break;
        }
        match (res.next_offset_a, res.next_offset_b) {
            (Some(na), Some(nb)) if na > cur_a || nb > cur_b => (cur_a, cur_b) = (na, nb),
            _ => break,
        }
    }

    let equal = done && all_diffs.is_empty() && tail_a_bytes == 0 && tail_b_bytes == 0;
    Ok(DiffSummary {
        diffs: all_diffs,
        bytes_compared: total_compared,
        file_size_a: handle_a.file_size(),
        file_size_b: handle_b.file_size(),
        tail_a_bytes,
        tail_b_bytes,
        done,
        equal,
        stop_reason,
    })
}

fn write_diff_human(summary: &DiffSummary, out: &mut impl Write) -> Result<(), CliError> {
    if summary.equal {
        writeln!(
            out,
            "Files are identical ({} bytes compared).",
            summary.bytes_compared
        )?;
        return Ok(());
    }
    for run in &summary.diffs {
        writeln!(
            out,
            "0x{:x} / 0x{:x} ({}B): a={} b={}",
            run.offset_a,
            run.offset_b,
            run.len,
            encode_hex_lower(&run.preview_a),
            encode_hex_lower(&run.preview_b),
        )?;
    }
    if summary.tail_a_bytes > 0 || summary.tail_b_bytes > 0 {
        writeln!(
            out,
            "Trailing length mismatch: tail_a={} bytes, tail_b={} bytes",
            summary.tail_a_bytes, summary.tail_b_bytes
        )?;
    }
    if !summary.done {
        writeln!(
            out,
            "(stopped early: {}; {} diff run(s) shown)",
            summary.stop_reason.as_str(),
            summary.diffs.len()
        )?;
    }
    Ok(())
}

fn write_diff_toon(
    args: &DiffArgs,
    summary: &DiffSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let cap = summary
        .diffs
        .len()
        .saturating_mul(CLI_ROW_ESTIMATE_BYTES)
        .saturating_add(CLI_HEADER_INIT_CAP);
    let mut buf = String::with_capacity(cap);
    {
        let mut w = ToonWriter::new(&mut buf);
        w.write_field_str("file_a", &args.file_a.to_string_lossy());
        w.write_field_str("file_b", &args.file_b.to_string_lossy());
        w.write_field_bool("equal", summary.equal);
        w.write_field_bool("done", summary.done);
        w.write_field_str("stop_reason", summary.stop_reason.as_str());
        w.write_field_u64("bytes_compared", summary.bytes_compared);
        w.write_field_u64("file_size_a", summary.file_size_a);
        w.write_field_u64("file_size_b", summary.file_size_b);
        w.write_field_u64("tail_a_bytes", summary.tail_a_bytes);
        w.write_field_u64("tail_b_bytes", summary.tail_b_bytes);
        if summary.diffs.is_empty() {
            w.write_empty_array_field("diffs");
        } else {
            w.write_table_header(
                "diffs",
                summary.diffs.len(),
                &["offset_a", "offset_b", "len", "preview_a", "preview_b"],
            );
            for run in &summary.diffs {
                w.push_raw("  ");
                w.write_hex_u64(run.offset_a);
                w.push_char('\t');
                w.write_hex_u64(run.offset_b);
                w.push_char('\t');
                w.write_u64(run.len);
                w.push_char('\t');
                w.write_cell_str(&encode_hex_lower(&run.preview_a));
                w.push_char('\t');
                w.write_cell_str(&encode_hex_lower(&run.preview_b));
                w.push_char('\n');
            }
        }
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_diff_json(
    args: &DiffArgs,
    summary: &DiffSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let diffs_json: Vec<serde_json::Value> = summary
        .diffs
        .iter()
        .map(|r| {
            serde_json::json!({
                "offset_a": r.offset_a,
                "offset_b": r.offset_b,
                "len": r.len,
                "preview_a": encode_hex_lower(&r.preview_a),
                "preview_b": encode_hex_lower(&r.preview_b),
            })
        })
        .collect();
    let obj = serde_json::json!({
        "file_a": args.file_a.to_string_lossy(),
        "file_b": args.file_b.to_string_lossy(),
        "equal": summary.equal,
        "done": summary.done,
        "stop_reason": summary.stop_reason.as_str(),
        "bytes_compared": summary.bytes_compared,
        "file_size_a": summary.file_size_a,
        "file_size_b": summary.file_size_b,
        "tail_a_bytes": summary.tail_a_bytes,
        "tail_b_bytes": summary.tail_b_bytes,
        "diffs": diffs_json,
    });
    writeln!(out, "{}", obj)?;
    Ok(())
}

/// Runs streaming SIMD-accelerated binary diff between two files.
/// Returns exit code `0` ONLY when full comparison reaches EOF with zero differences,
/// `1` when differences or length mismatch exist, and `Err` (exit `2`) on errors.
pub fn run_diff_command(
    args: &DiffArgs,
    backing_config: &BackingConfig,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let start_a = parse_cli_offset("--offset-a", &args.offset_a)?;
    let start_b = parse_cli_offset("--offset-b", &args.offset_b)?;
    let max_len = match args.length.as_deref() {
        Some(raw) => Some(parse_cli_offset("--length", raw)?),
        None => None,
    };

    let backing_a = FileBacking::open(&args.file_a, backing_config)?;
    let backing_b = FileBacking::open(&args.file_b, backing_config)?;
    let mut handle_a = backing_a.read_handle();
    let mut handle_b = backing_b.read_handle();

    let summary = execute_diff_loop(
        &mut handle_a,
        &mut handle_b,
        start_a,
        start_b,
        max_len,
        args.max_diffs,
    )?;

    match args.format {
        OutputFormat::Human => write_diff_human(&summary, out)?,
        OutputFormat::Toon => write_diff_toon(args, &summary, out)?,
        OutputFormat::Json => write_diff_json(args, &summary, out)?,
    }
    out.flush()?;
    Ok(if summary.equal { 0 } else { 1 })
}
