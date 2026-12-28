//! CLI `hexing-unit derive` subcommand for zero-disk or atomic-output byte carving & transforms (Stage 3B).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clap::Args;

use crate::backing::{BackingConfig, FileBacking};
use crate::buffered_file::size::parse_offset_or_size;
use crate::cli::{CliError, OutputFormat};
use crate::search_context::printable_ascii_preview;
use crate::toon::{encode_hex_lower, ToonWriter};
use crate::transform::{
    execute_pipeline, format_pipeline_producer, parse_step_spec, validate_explicit_input_len,
    TransformStep, DEFAULT_DERIVED_MAX_INPUT_BYTES, DEFAULT_DERIVED_MAX_OUTPUT_BYTES,
    DERIVED_PREVIEW_BYTES, HARD_MAX_DERIVED_OUTPUT_BYTES, MAX_TRANSFORM_STEPS,
};

const CLI_DERIVE_OUT_INIT_CAP: usize = 512;
const TEMP_FILE_MAX_ATTEMPTS: usize = 16;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Arguments for `hexing-unit derive <FILE>`.
#[derive(Debug, Clone, Args)]
pub struct DeriveArgs {
    /// Input file to carve and transform
    pub file: PathBuf,
    /// Start byte offset (supports decimal, 0x hex, or KiB/MiB suffixes)
    #[arg(short = 'o', long = "offset", default_value = "0")]
    pub offset: String,
    /// Input byte length to carve (half-open [offset, offset+length); 1..=64MiB; omitted reads to EOF if <= 16MiB)
    #[arg(short = 'l', long = "length")]
    pub length: Option<String>,
    /// Repeatable transform step in pipeline order (e.g. --step base64 --step gzip --step xor:5a)
    #[arg(short = 's', long = "step")]
    pub steps: Vec<String>,
    /// Maximum transformed output bytes (1..=64MiB, default 16MiB)
    #[arg(long = "max-output")]
    pub max_output: Option<String>,
    /// Write raw transformed bytes atomically to a file (rejects symlinks/FIFOs)
    #[arg(long = "out")]
    pub out: Option<PathBuf>,
    /// Allow atomic overwrite of an existing regular --out file
    #[arg(long = "force", requires = "out")]
    pub force: bool,
    /// Write raw transformed bytes directly to stdout (no trailing newline)
    #[arg(long = "raw", conflicts_with_all = ["out", "format"])]
    pub raw: bool,
    /// Metadata output format: human | toon | json
    #[arg(short = 'f', long = "format", value_enum)]
    pub format: Option<OutputFormat>,
}

struct DeriveSummary<'a> {
    file: &'a Path,
    source_start: u64,
    source_end: u64,
    input_bytes: usize,
    output_bytes: usize,
    producer: &'a str,
    preview_hex: String,
    preview_ascii: String,
    preview_truncated: bool,
    out_path: Option<&'a Path>,
}

/// Executes `hexing-unit derive`: exit code `0` on success, `2` on all errors.
pub fn run_derive_command(
    args: &DeriveArgs,
    backing_config: &BackingConfig,
    out: &mut impl Write,
) -> Result<u8, CliError> {
    validate_cli_derive_flags(args)?;
    let offset = parse_cli_u64("--offset", &args.offset)?;
    let explicit_len = args
        .length
        .as_deref()
        .map(|s| parse_cli_u64("--length", s))
        .transpose()?;
    if let Some(len) = explicit_len {
        validate_explicit_input_len(len).map_err(|e| CliError::usage(e.to_string()))?;
    }
    let max_output = parse_cli_max_output(args.max_output.as_deref())?;
    let steps = parse_cli_steps(&args.steps)?;

    // Read input slice and drop FileBacking BEFORE touching --out (prevents self-clobber / SIGBUS).
    let (input_bytes_vec, actual_in) = read_cli_input_slice(
        &args.file,
        backing_config,
        offset,
        explicit_len,
        &steps,
        max_output,
    )?;
    let source_end = offset.saturating_add(actual_in as u64);
    let output = execute_pipeline(input_bytes_vec, &steps, max_output, false)
        .map_err(|e| CliError::runtime(e.to_string()))?;

    if args.raw {
        out.write_all(&output)?;
        out.flush()?;
        return Ok(0);
    }

    if let Some(ref dest) = args.out {
        write_file_atomically(dest, &output, args.force)?;
    }

    let producer = format_pipeline_producer(&steps);
    let preview_len = output.len().min(DERIVED_PREVIEW_BYTES);
    let summary = DeriveSummary {
        file: &args.file,
        source_start: offset,
        source_end,
        input_bytes: actual_in,
        output_bytes: output.len(),
        producer: &producer,
        preview_hex: encode_hex_lower(&output[..preview_len]),
        preview_ascii: printable_ascii_preview(&output[..preview_len]),
        preview_truncated: output.len() > DERIVED_PREVIEW_BYTES,
        out_path: args.out.as_deref(),
    };

    match args.format.unwrap_or(OutputFormat::Human) {
        OutputFormat::Human => write_derive_human(&summary, out)?,
        OutputFormat::Toon => write_derive_toon(&summary, out)?,
        OutputFormat::Json => write_derive_json(&summary, out)?,
    }
    out.flush()?;
    Ok(0)
}

fn validate_cli_derive_flags(args: &DeriveArgs) -> Result<(), CliError> {
    if args.raw && (args.out.is_some() || args.format.is_some()) {
        return Err(CliError::usage(
            "--raw cannot be combined with --out or --format",
        ));
    }
    if args.force && args.out.is_none() {
        return Err(CliError::usage("--force requires --out <PATH>"));
    }
    Ok(())
}

fn parse_cli_u64(flag: &str, raw: &str) -> Result<u64, CliError> {
    parse_offset_or_size(raw)
        .map_err(|e| CliError::usage(format!("invalid {} '{}': {}", flag, raw, e)))
}

fn parse_cli_max_output(raw: Option<&str>) -> Result<usize, CliError> {
    let Some(s) = raw else {
        return Ok(DEFAULT_DERIVED_MAX_OUTPUT_BYTES);
    };
    let val = parse_cli_u64("--max-output", s)?;
    if val == 0 || val > HARD_MAX_DERIVED_OUTPUT_BYTES as u64 {
        return Err(CliError::usage(format!(
            "--max-output must be between 1 and {} bytes",
            HARD_MAX_DERIVED_OUTPUT_BYTES
        )));
    }
    Ok(val as usize)
}

fn parse_cli_steps(raw_steps: &[String]) -> Result<Vec<TransformStep>, CliError> {
    if raw_steps.is_empty() {
        return Ok(vec![TransformStep::Slice]);
    }
    if raw_steps.len() > MAX_TRANSFORM_STEPS {
        return Err(CliError::usage(format!(
            "Transform pipeline exceeds maximum of {} steps",
            MAX_TRANSFORM_STEPS
        )));
    }
    let mut parsed = Vec::with_capacity(raw_steps.len());
    for raw in raw_steps {
        parsed.push(parse_step_spec(raw).map_err(|e| CliError::usage(e.to_string()))?);
    }
    Ok(parsed)
}

fn read_cli_input_slice(
    file: &Path,
    backing_config: &BackingConfig,
    offset: u64,
    explicit_len: Option<u64>,
    steps: &[TransformStep],
    max_output: usize,
) -> Result<(Vec<u8>, usize), CliError> {
    let backing = FileBacking::open(file, backing_config)?;
    let handle = backing.read_handle();
    let file_size = handle.file_size();
    if offset > file_size {
        return Err(CliError::runtime(format!(
            "offset 0x{:x} exceeds file size ({} bytes)",
            offset, file_size
        )));
    }
    let remaining = file_size.saturating_sub(offset);
    let want_len = match explicit_len {
        Some(req_len) => {
            if remaining == 0 {
                return Err(CliError::runtime(format!(
                    "offset 0x{:x} is at EOF ({} bytes)",
                    offset, file_size
                )));
            }
            req_len.min(remaining) as usize
        }
        None => {
            if remaining > DEFAULT_DERIVED_MAX_INPUT_BYTES as u64 {
                return Err(CliError::usage(format!(
                    "remaining {} bytes from offset 0x{:x} exceeds default omitted-length cap ({} bytes); pass --length",
                    remaining, offset, DEFAULT_DERIVED_MAX_INPUT_BYTES
                )));
            }
            remaining as usize
        }
    };
    if steps.first().is_some_and(TransformStep::is_same_length) && want_len > max_output {
        return Err(CliError::runtime(format!(
            "Transform output ({} bytes) exceeds --max-output limit of {} bytes",
            want_len, max_output
        )));
    }
    let mut buf = crate::os_io::try_alloc_zeroed_vec(want_len)?;
    let mut got = 0usize;
    while got < want_len {
        let end = (got + crate::config::CLI_STREAM_CHUNK_BYTES).min(want_len);
        let n = handle.read_at_guarded(offset.saturating_add(got as u64), &mut buf[got..end])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    buf.truncate(got);
    Ok((buf, got))
}

fn validate_out_target(dest: &Path, force: bool) -> Result<(), CliError> {
    match fs::symlink_metadata(dest) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(CliError::runtime(format!(
                    "Refusing to write to symlink '{}'",
                    dest.display()
                )));
            }
            if !ft.is_file() {
                return Err(CliError::runtime(format!(
                    "Refusing to write to non-regular file '{}'",
                    dest.display()
                )));
            }
            if !force {
                return Err(CliError::runtime(format!(
                    "Output file '{}' already exists (pass --force to overwrite atomically)",
                    dest.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(CliError::from(err)),
    }
}

fn create_sibling_temp_file(dest: &Path) -> Result<(PathBuf, fs::File), CliError> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let pid = std::process::id();
    for _ in 0..TEMP_FILE_MAX_ATTEMPTS {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".hexing_derive_{}_{}.tmp", pid, seq));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(f) => return Ok((candidate, f)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(CliError::from(err)),
        }
    }
    Err(CliError::runtime(
        "Failed to allocate unique sibling temporary file for --out",
    ))
}

fn write_file_atomically(dest: &Path, data: &[u8], force: bool) -> Result<(), CliError> {
    validate_out_target(dest, force)?;
    let (tmp_path, mut tmp_file) = create_sibling_temp_file(dest)?;
    let write_res = tmp_file.write_all(data).and_then(|_| tmp_file.flush());
    drop(tmp_file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::from(err));
    }

    let publish_res = if force {
        validate_out_target(dest, true).and_then(|_| fs::rename(&tmp_path, dest).map_err(CliError::from))
    } else {
        match fs::hard_link(&tmp_path, dest) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(CliError::runtime(
                format!(
                    "Output file '{}' already exists (pass --force to overwrite atomically)",
                    dest.display()
                ),
            )),
            Err(err) => Err(CliError::from(err)),
        }
    };
    if publish_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    publish_res
}

fn write_derive_human(s: &DeriveSummary<'_>, out: &mut impl Write) -> Result<(), CliError> {
    writeln!(
        out,
        "Derived {} [0x{:x}..0x{:x}) ({}B -> {}B) via {}",
        s.file.display(),
        s.source_start,
        s.source_end,
        s.input_bytes,
        s.output_bytes,
        s.producer
    )?;
    if let Some(dest) = s.out_path {
        writeln!(out, "  wrote: {}", dest.display())?;
    }
    let suffix = if s.preview_truncated { " (truncated)" } else { "" };
    writeln!(out, "  preview_hex: {}{}", s.preview_hex, suffix)?;
    writeln!(out, "  preview_ascii: {}", s.preview_ascii)?;
    Ok(())
}

fn write_derive_toon(s: &DeriveSummary<'_>, out: &mut impl Write) -> Result<(), CliError> {
    let mut buf = String::with_capacity(CLI_DERIVE_OUT_INIT_CAP);
    {
        let mut w = ToonWriter::new(&mut buf);
        w.write_field_str("status", "ok");
        w.write_field_str("file", &s.file.to_string_lossy());
        w.write_field_u64("source_start", s.source_start);
        w.write_field_u64("source_end", s.source_end);
        w.write_field_u64("input_bytes", s.input_bytes as u64);
        w.write_field_u64("output_bytes", s.output_bytes as u64);
        w.write_field_str("producer", s.producer);
        w.write_field_str("preview_hex", &s.preview_hex);
        w.write_field_str("preview_ascii", &s.preview_ascii);
        w.write_field_bool("preview_truncated", s.preview_truncated);
        if let Some(dest) = s.out_path {
            w.write_field_str("out_path", &dest.to_string_lossy());
        }
    }
    out.write_all(buf.as_bytes())?;
    Ok(())
}

fn write_derive_json(s: &DeriveSummary<'_>, out: &mut impl Write) -> Result<(), CliError> {
    let mut map = serde_json::Map::new();
    map.insert("status".to_string(), serde_json::Value::String("ok".to_string()));
    map.insert("file".to_string(), serde_json::Value::String(s.file.to_string_lossy().into_owned()));
    map.insert("source_start".to_string(), serde_json::Value::from(s.source_start));
    map.insert("source_end".to_string(), serde_json::Value::from(s.source_end));
    map.insert("input_bytes".to_string(), serde_json::Value::from(s.input_bytes));
    map.insert("output_bytes".to_string(), serde_json::Value::from(s.output_bytes));
    map.insert("producer".to_string(), serde_json::Value::String(s.producer.to_string()));
    map.insert("preview_hex".to_string(), serde_json::Value::String(s.preview_hex.clone()));
    map.insert("preview_ascii".to_string(), serde_json::Value::String(s.preview_ascii.clone()));
    map.insert("preview_truncated".to_string(), serde_json::Value::Bool(s.preview_truncated));
    if let Some(dest) = s.out_path {
        map.insert("out_path".to_string(), serde_json::Value::String(dest.to_string_lossy().into_owned()));
    }
    writeln!(out, "{}", serde_json::Value::Object(map))?;
    Ok(())
}
