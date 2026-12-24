//! Streaming CLI `search` and `diff` command implementations and formatters.

use std::io::Write;
use std::sync::atomic::AtomicBool;

use crate::backing::{BackingConfig, FileBacking};
use crate::buffered_file::is_bidi_or_zero_width;
use crate::cli::{parse_cli_offset, CliError, DiffArgs, OutputFormat, SearchArgs};
use crate::config::{
    CLI_BATCH_LIMIT, CLI_HEADER_INIT_CAP, CLI_ROW_ESTIMATE_BYTES, DEFAULT_DIFF_CHUNK_BYTES,
    DEFAULT_DIFF_PREVIEW_BYTES, DEFAULT_SEARCH_OVERLAP_BYTES, DEFAULT_STREAM_CHUNK_BYTES,
};
use crate::diff_stream::{stream_diff_handles, DiffBudget, DiffRun, DiffStopReason};
use crate::search::{ParsedSearchQuery, QueryMode, SearchQueryOptions};
use crate::search_stream::{stream_search_range, SearchBudget, SearchDirection};
use crate::toon::{encode_hex_lower, ToonWriter};

#[derive(Debug, Clone)]
struct CliSearchHit {
    file: String,
    offset: u64,
    len: usize,
    preview: String,
}

struct SearchSummary {
    hits: Vec<CliSearchHit>,
    bytes_scanned: u64,
    truncated: bool,
}

fn search_single_file(
    file_path: &std::path::Path,
    pattern: &str,
    query_opts: SearchQueryOptions,
    offset: u64,
    max_len: Option<u64>,
    max_matches: usize,
    backing_config: &BackingConfig,
    summary: &mut SearchSummary,
) -> Result<(), CliError> {
    let backing = FileBacking::open(file_path, backing_config)?;
    let mut handle = backing.read_handle();
    let file_size = handle.file_size();
    if offset >= file_size {
        return Ok(());
    }
    let range_bound = max_len.map(|l| offset.saturating_add(l).min(file_size));
    let cancel = AtomicBool::new(false);
    let mut cursor = offset;

    loop {
        let batch_limit = if max_matches > 0 {
            let rem = max_matches.saturating_sub(summary.hits.len());
            if rem == 0 {
                summary.truncated = true;
                break;
            }
            rem
        } else {
            CLI_BATCH_LIMIT
        };

        let budget = SearchBudget {
            max_matches: batch_limit,
            max_scan_bytes: 0,
            timeout_ms: 0,
            chunk_bytes: DEFAULT_STREAM_CHUNK_BYTES,
            overlap_bytes: DEFAULT_SEARCH_OVERLAP_BYTES,
            include_preview: true,
        };
        let res = stream_search_range(
            &mut handle,
            file_path,
            pattern,
            query_opts,
            cursor,
            range_bound,
            SearchDirection::Forward,
            budget,
            &cancel,
            None,
        )?;
        summary.bytes_scanned = summary.bytes_scanned.saturating_add(res.bytes_scanned);
        append_search_hits(file_path, max_matches, &res.matches, res.done, summary);

        if max_matches > 0 && summary.hits.len() >= max_matches {
            if !res.done {
                summary.truncated = true;
            }
            break;
        }
        if res.done {
            break;
        }
        match res.next_offset {
            Some(next) if next > cursor => cursor = next,
            _ => break,
        }
    }
    Ok(())
}

fn append_search_hits(
    file_path: &std::path::Path,
    max_matches: usize,
    matches: &[crate::buffered_file::GrepMatch],
    done: bool,
    summary: &mut SearchSummary,
) {
    let display = file_path.to_string_lossy();
    for m in matches {
        summary.hits.push(CliSearchHit {
            file: display.clone().into_owned(),
            offset: m.start,
            len: m.end.saturating_sub(m.start) as usize,
            preview: m.preview.clone(),
        });
        if max_matches > 0 && summary.hits.len() >= max_matches {
            summary.truncated = !done;
            break;
        }
    }
}

fn sanitize_human_preview(raw: &str) -> String {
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

fn write_search_output(
    args: &SearchArgs,
    summary: &SearchSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    match args.format {
        OutputFormat::Human => {
            let multi_file = args.files.len() > 1;
            for hit in &summary.hits {
                let safe_preview = sanitize_human_preview(&hit.preview);
                if multi_file {
                    writeln!(
                        out,
                        "{}:0x{:x} ({}B): {}",
                        hit.file, hit.offset, hit.len, safe_preview
                    )?;
                } else {
                    writeln!(out, "0x{:x} ({}B): {}", hit.offset, hit.len, safe_preview)?;
                }
            }
        }
        OutputFormat::Toon => write_search_toon(args, summary, out)?,
        OutputFormat::Json => write_search_json(args, summary, out)?,
    }
    out.flush()?;
    Ok(())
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
        w.write_table_header(
            "matches",
            summary.hits.len(),
            &["file", "offset", "len", "preview"],
        );
        for hit in &summary.hits {
            w.push_raw("  ");
            w.write_cell_str(&hit.file);
            w.push_char('\t');
            w.write_hex_u64(hit.offset);
            w.push_char('\t');
            w.write_u64(hit.len as u64);
            w.push_char('\t');
            w.write_cell_str(&hit.preview);
            w.push_char('\n');
        }
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_search_json(
    args: &SearchArgs,
    summary: &SearchSummary,
    out: &mut impl Write,
) -> Result<(), CliError> {
    let matches_json: Vec<serde_json::Value> = summary
        .hits
        .iter()
        .map(|h| {
            serde_json::json!({
                "file": h.file,
                "offset": h.offset,
                "len": h.len,
                "preview": h.preview,
            })
        })
        .collect();
    let obj = serde_json::json!({
        "pattern": args.pattern,
        "match_count": summary.hits.len(),
        "bytes_scanned": summary.bytes_scanned,
        "truncated": summary.truncated,
        "matches": matches_json,
    });
    writeln!(out, "{}", obj)?;
    Ok(())
}

/// Runs streaming regex/literal/hex search across one or more files.
/// Returns exit code `0` if any match was found, `1` if zero matches, or `Err` (exit `2`).
pub fn run_search_command(
    args: &SearchArgs,
    backing_config: &BackingConfig,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    let offset = parse_cli_offset("--offset", &args.offset)?;
    let max_len = match args.length.as_deref() {
        Some(raw) => Some(parse_cli_offset("--length", raw)?),
        None => None,
    };
    let query_opts = SearchQueryOptions {
        mode: if args.hex {
            QueryMode::Hex
        } else {
            QueryMode::Text
        },
        literal: args.literal,
        case_insensitive: args.ignore_case.then_some(true),
    };
    let parsed = ParsedSearchQuery::parse_with_options(&args.pattern, query_opts)
        .map_err(|e| CliError::usage(e.to_string()))?;
    if parsed.regex.is_none() {
        return Err(CliError::usage("search pattern cannot be empty"));
    }

    let mut summary = SearchSummary {
        hits: Vec::new(),
        bytes_scanned: 0,
        truncated: false,
    };
    for file_path in &args.files {
        if args.max_matches > 0 && summary.hits.len() >= args.max_matches {
            summary.truncated = true;
            break;
        }
        search_single_file(
            file_path,
            &args.pattern,
            query_opts,
            offset,
            max_len,
            args.max_matches,
            backing_config,
            &mut summary,
        )?;
    }

    write_search_output(args, &summary, out)?;
    Ok(if summary.hits.is_empty() { 1 } else { 0 })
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
    handle_a: &mut crate::backing::BackingReadHandle,
    handle_b: &mut crate::backing::BackingReadHandle,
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
            w.push_raw(&encode_hex_lower(&run.preview_a));
            w.push_char('\t');
            w.push_raw(&encode_hex_lower(&run.preview_b));
            w.push_char('\n');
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
