use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::app_config::WorkspaceConfig;
use crate::config::{
    fuzzy_score_consts, ASCII_CR, ASCII_TAB, CLI_ASCII_PRINTABLE_MIN,
    WORKSPACE_BINARY_CONTROL_DIVISOR, WORKSPACE_BINARY_SNIFF_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntry {
    /// Workspace-relative POSIX-style path (e.g. `src/main.rs`).
    pub relative_path: String,
    /// Full canonical/resolved path inside `boundary_root`.
    pub full_path: PathBuf,
    pub size_bytes: u64,
    pub is_binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceWalkResult {
    pub workspace_root: PathBuf,
    pub entries: Vec<WorkspaceEntry>,
    pub truncated: bool,
}

/// Single shared workspace file walker used by both TUI `Ctrl+p` picker and
/// MCP `list_workspace_files`. Replaces `fff-search`.
#[derive(Debug, Clone)]
pub struct WorkspaceWalker {
    boundary_root: PathBuf,
    config: WorkspaceConfig,
}

impl WorkspaceWalker {
    pub fn new(boundary_root: PathBuf, config: WorkspaceConfig) -> Self {
        let canonical = boundary_root
            .canonicalize()
            .unwrap_or_else(|_| boundary_root.clone());
        Self {
            boundary_root: canonical,
            config,
        }
    }

    pub fn root(&self) -> &Path {
        &self.boundary_root
    }

    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    /// Walks regular files starting from `start_dir`, strictly confined within
    /// `self.boundary_root`.
    ///
    /// - Prunes `.git` directories inside `filter_entry` so `.git/objects` never
    ///   exhausts `max_entries`.
    /// - Checks `meta.is_file()` before any open so FIFOs/sockets/devices never hang.
    /// - Skips broken symlinks and symlinks pointing outside `boundary_root`.
    /// - When `sniff_binary == false`, classifies `is_binary` in O(1) via extension/name
    ///   with zero per-file `open()`/`read()` syscalls.
    /// - When `sniff_binary == true`, reads at most 512 bytes from regular files only.
    pub fn walk(
        &self,
        start_dir: &Path,
        sniff_binary: bool,
    ) -> io::Result<WorkspaceWalkResult> {
        let canonical_start = start_dir.canonicalize()?;
        let rel_start = canonical_start
            .strip_prefix(&self.boundary_root)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "path '{}' escapes workspace root '{}'",
                        start_dir.display(),
                        self.boundary_root.display()
                    ),
                )
            })?;
        if rel_start
            .components()
            .any(|c| c.as_os_str() == ".git")
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "access to .git internals is restricted".to_string(),
            ));
        }

        let builder = self.build_walk_builder(&canonical_start);
        let mut entries = Vec::new();
        let mut truncated = false;

        for result in builder.build() {
            let Ok(dir_entry) = result else {
                continue;
            };
            if dir_entry.depth() == 0 {
                continue;
            }
            let Some(entry) = self.inspect_entry(dir_entry.path(), sniff_binary) else {
                continue;
            };
            if entries.len() >= self.config.max_entries {
                truncated = true;
                break;
            }
            entries.push(entry);
        }

        Ok(WorkspaceWalkResult {
            workspace_root: self.boundary_root.clone(),
            entries,
            truncated,
        })
    }

    fn build_walk_builder(&self, canonical_start: &Path) -> WalkBuilder {
        let mut builder = WalkBuilder::new(canonical_start);
        builder
            .max_depth(Some(self.config.max_depth))
            .hidden(!self.config.include_hidden)
            .require_git(false)
            .git_ignore(self.config.respect_gitignore)
            .git_global(self.config.respect_gitignore)
            .git_exclude(self.config.respect_gitignore)
            .parents(self.config.respect_gitignore)
            .follow_links(false)
            .sort_by_file_path(|a, b| a.cmp(b))
            .filter_entry(|entry| !(entry.depth() > 0 && entry.file_name() == ".git"));
        builder
    }

    fn inspect_entry(&self, path: &Path, sniff_binary: bool) -> Option<WorkspaceEntry> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        if !path.starts_with(&self.boundary_root) {
            return None;
        }
        let rel = path
            .strip_prefix(&self.boundary_root)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        let size_bytes = meta.len();
        let is_binary = if sniff_binary {
            sniff_regular_file_binary(path, size_bytes)
        } else {
            heuristic_is_binary(path)
        };
        Some(WorkspaceEntry {
            relative_path: rel,
            full_path: path.to_path_buf(),
            size_bytes,
            is_binary,
        })
    }
}

/// O(1) extension/filename binary heuristic (zero disk I/O).
pub fn heuristic_is_binary(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "bin"
            | "dat"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "a"
            | "o"
            | "obj"
            | "elf"
            | "wasm"
            | "class"
            | "jar"
            | "pyc"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "bmp"
            | "pdf"
            | "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "tar"
            | "rar"
            | "mp3"
            | "mp4"
            | "wav"
            | "ogg"
            | "flac"
            | "avi"
            | "mkv"
            | "ttf"
            | "otf"
            | "woff"
            | "woff2"
            | "sqlite"
            | "db"
            | "img"
            | "iso"
    )
}

fn sniff_regular_file_binary(path: &Path, size_bytes: u64) -> bool {
    if size_bytes == 0 {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return heuristic_is_binary(path);
    };
    let mut buf = [0u8; WORKSPACE_BINARY_SNIFF_BYTES];
    let Ok(n) = file.read(&mut buf) else {
        return heuristic_is_binary(path);
    };
    let sample = &buf[..n];
    if sample.contains(&0) {
        return true;
    }
    let non_text = sample
        .iter()
        .filter(|&&b| {
            b < ASCII_TAB
                || (b > ASCII_CR && b < CLI_ASCII_PRINTABLE_MIN)
                || b == u8::MAX >> 1
        })
        .count();
    non_text.saturating_mul(WORKSPACE_BINARY_CONTROL_DIVISOR) > sample.len()
}

/// Deterministic fuzzy subsequence matcher + scorer over `WorkspaceEntry` slices.
/// Used by both TUI `Ctrl+p` picker and MCP `list_workspace_files` query filter.
pub fn fuzzy_filter_entries<'a>(
    entries: &'a [WorkspaceEntry],
    query: &str,
    limit: usize,
) -> Vec<&'a WorkspaceEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return entries.iter().take(limit).collect();
    }

    let needle: Vec<char> = trimmed.to_lowercase().chars().collect();
    let mut scored: Vec<(u32, &'a WorkspaceEntry)> = entries
        .iter()
        .filter_map(|entry| {
            score_fuzzy_match(&entry.relative_path, &needle).map(|score| (score, entry))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.relative_path.len().cmp(&b.1.relative_path.len()))
            .then_with(|| a.1.relative_path.cmp(&b.1.relative_path))
    });
    scored.into_iter().take(limit).map(|(_, e)| e).collect()
}

fn score_fuzzy_match(candidate: &str, needle: &[char]) -> Option<u32> {
    if needle.is_empty() {
        return Some(fuzzy_score_consts::BASE);
    }
    let hay: Vec<char> = candidate.to_lowercase().chars().collect();
    let mut score: u32 = fuzzy_score_consts::BASE;
    let mut needle_idx = 0usize;
    let mut prev_match_idx: Option<usize> = None;

    for (idx, &ch) in hay.iter().enumerate() {
        if ch == needle[needle_idx] {
            if idx == 0 {
                score += fuzzy_score_consts::BOUNDARY_BONUS;
            } else {
                let prev = hay[idx - 1];
                if matches!(prev, '/' | '\\' | '_' | '-' | '.' | ' ') {
                    score += fuzzy_score_consts::BOUNDARY_BONUS;
                }
            }
            if let Some(prev_idx) = prev_match_idx {
                if idx == prev_idx + 1 {
                    score += fuzzy_score_consts::CONSECUTIVE_BONUS;
                }
            } else {
                let early_bonus = fuzzy_score_consts::EARLY_MATCH_MAX_BONUS
                    .saturating_sub(idx.min(fuzzy_score_consts::EARLY_MATCH_MAX_BONUS as usize) as u32);
                score += early_bonus;
            }
            prev_match_idx = Some(idx);
            needle_idx += 1;
            if needle_idx == needle.len() {
                return Some(score);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn walker_prunes_git_enforces_boundary_and_fuzzy_ranks() {
        let dir = std::env::temp_dir().join(format!(
            "hexing_walker_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".git/objects")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".git/objects/abc"), b"gitobj").unwrap();
        fs::write(dir.join("src/main.rs"), b"fn main() {}\n").unwrap();
        fs::write(dir.join("sample.bin"), [0x00, 0xFF, 0x01, 0x02]).unwrap();

        let cfg = WorkspaceConfig {
            max_entries: 100,
            max_depth: 8,
            include_hidden: true,
            respect_gitignore: false,
        };
        let walker = WorkspaceWalker::new(dir.clone(), cfg);
        let res = walker.walk(walker.root(), false).expect("walk ok");
        assert!(!res.truncated);
        assert!(res.entries.iter().all(|e| !e.relative_path.starts_with(".git")));
        assert!(res.entries.iter().any(|e| e.relative_path == "src/main.rs" && !e.is_binary));
        assert!(res.entries.iter().any(|e| e.relative_path == "sample.bin" && e.is_binary));

        // Escape check
        assert!(walker.walk(Path::new("/tmp"), false).is_err() || dir == Path::new("/tmp"));

        // Fuzzy ranking
        let hits = fuzzy_filter_entries(&res.entries, "main", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].relative_path, "src/main.rs");

        let _ = fs::remove_dir_all(&dir);
    }
}
