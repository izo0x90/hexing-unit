//! 3-mode `FileBacking` abstraction (`HeapSnapshot` | `Mmap` | `PagedPread`),
//! Smart Auto selection policy, and `(len, mtime)` staleness/SIGBUS protection.

use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use memmap2::{Mmap, MmapOptions};

use crate::config::{
    DEFAULT_HEAP_SNAPSHOT_THRESHOLD, DEFAULT_MAX_MEMORY_FALLBACK, DEFAULT_MMAP_RAM_FRACTION,
};
use crate::{os_io, Result};

/// User-selectable file backing strategy (`Auto` by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackingMode {
    #[default]
    Auto,
    Snapshot,
    Mmap,
    PagedPread,
}

impl BackingMode {
    /// Parses a CLI `--backing` string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "snapshot" | "heap" => Some(Self::Snapshot),
            "mmap" => Some(Self::Mmap),
            "pread" | "paged" | "paged_pread" => Some(Self::PagedPread),
            _ => None,
        }
    }

    /// Returns true if `Auto` or if this explicit backing mode already matches `kind`.
    #[inline]
    pub fn matches_kind(self, kind: BackingKind) -> bool {
        matches!(
            (self, kind),
            (Self::Auto, _)
                | (Self::Snapshot, BackingKind::HeapSnapshot)
                | (Self::Mmap, BackingKind::Mmap)
                | (Self::PagedPread, BackingKind::PagedPread)
        )
    }
}

/// Concrete active backing implementation on an open [`FileBacking`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackingKind {
    HeapSnapshot,
    Mmap,
    PagedPread,
}

impl BackingKind {
    /// Compact lowercase identifier for TOON v4.4 and status reporting.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HeapSnapshot => "snapshot",
            Self::Mmap => "mmap",
            Self::PagedPread => "pread",
        }
    }

    /// Compact uppercase badge label for TUI footer display.
    pub fn badge_str(&self) -> &'static str {
        match self {
            Self::HeapSnapshot => "HEAP",
            Self::Mmap => "MMAP",
            Self::PagedPread => "PREAD",
        }
    }
}

/// Policy configuration controlling Smart Auto selection and explicit CLI memory dials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackingConfig {
    pub mode: BackingMode,
    pub max_memory_bytes: Option<u64>,
    pub no_mmap: bool,
    pub preload: bool,
    pub heap_snapshot_threshold: u64,
    pub available_memory_bytes: u64,
}

impl BackingConfig {
    /// Effective global private-RAM budget: explicit `--max-memory` if set,
    /// otherwise `available_memory_bytes * DEFAULT_MMAP_RAM_FRACTION` (50% of available RAM).
    #[inline]
    pub fn effective_memory_budget(&self) -> u64 {
        self.max_memory_bytes.unwrap_or(
            ((self.available_memory_bytes as f64) * DEFAULT_MMAP_RAM_FRACTION) as u64,
        )
    }
}

impl Default for BackingConfig {
    fn default() -> Self {
        Self {
            mode: BackingMode::Auto,
            max_memory_bytes: None,
            no_mmap: false,
            preload: false,
            heap_snapshot_threshold: DEFAULT_HEAP_SNAPSHOT_THRESHOLD,
            available_memory_bytes: DEFAULT_MAX_MEMORY_FALLBACK,
        }
    }
}

/// File identity snapshot (`len`, `mtime`) captured at open time to detect
/// external mutation or truncation before dereferencing mapped pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    pub len: u64,
    pub mtime_secs: Option<i64>,
    pub mtime_nanos: u32,
}

impl FileFingerprint {
    /// Extracts length and Unix epoch modification time from [`Metadata`].
    pub fn from_metadata(meta: &Metadata) -> Self {
        let len = meta.len();
        let (mtime_secs, mtime_nanos) = match meta.modified() {
            Ok(sys_time) => match sys_time.duration_since(UNIX_EPOCH) {
                Ok(dur) => (Some(dur.as_secs() as i64), dur.subsec_nanos()),
                Err(err) => {
                    let dur = err.duration();
                    (Some(-(dur.as_secs() as i64)), dur.subsec_nanos())
                }
            },
            Err(_) => (None, 0),
        };
        Self {
            len,
            mtime_secs,
            mtime_nanos,
        }
    }

    /// Captures a [`FileFingerprint`] directly from an open [`File`] via `fstat`.
    pub fn from_file(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self::from_metadata(&meta))
    }
}

/// Result of comparing live file metadata against the open-time [`FileFingerprint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreshnessStatus {
    Fresh,
    Modified { current_len: u64 },
    Truncated { current_len: u64 },
}

enum BackingInner {
    HeapSnapshot { data: Arc<Vec<u8>> },
    Mmap { file: File, mmap: Mmap },
    PagedPread { file: File },
}

/// Deterministic Smart Auto policy implementing Track 2 Proposal 2A.
///
/// - Zero-byte files always resolve to [`BackingKind::HeapSnapshot`] (avoids POSIX `mmap` `EINVAL`).
/// - When `config.no_mmap` is true, [`BackingKind::Mmap`] is never returned.
pub fn resolve_backing_kind(file_len: u64, config: &BackingConfig) -> BackingKind {
    if file_len == 0 {
        return BackingKind::HeapSnapshot;
    }

    match config.mode {
        BackingMode::Snapshot => BackingKind::HeapSnapshot,
        BackingMode::PagedPread => BackingKind::PagedPread,
        BackingMode::Mmap => {
            if config.no_mmap {
                BackingKind::PagedPread
            } else {
                BackingKind::Mmap
            }
        }
        BackingMode::Auto => {
            let effective_budget = config.effective_memory_budget();
            let snapshot_limit = config.heap_snapshot_threshold.min(effective_budget);

            if file_len <= snapshot_limit {
                BackingKind::HeapSnapshot
            } else if !config.no_mmap && file_len <= effective_budget {
                BackingKind::Mmap
            } else {
                BackingKind::PagedPread
            }
        }
    }
}

/// Unified 3-mode file backing handle owning the underlying `HeapSnapshot`, `Mmap`,
/// or `PagedPread` storage, open-time fingerprint, staleness flag, and RAM accounting.
pub struct FileBacking {
    path: PathBuf,
    inner: BackingInner,
    fingerprint: FileFingerprint,
    live_fingerprint: FileFingerprint,
    stale: bool,
    ram_bytes: u64,
}

impl FileBacking {
    /// Opens `path` using the resolved [`BackingKind`], with transparent fallback from
    /// `Mmap` to `PagedPread` if the OS refuses to map the file.
    pub fn open(path: &Path, config: &BackingConfig) -> Result<Self> {
        let file = File::open(path)?;
        let mut fingerprint = FileFingerprint::from_file(&file)?;
        let kind = resolve_backing_kind(fingerprint.len, config);

        let (inner, ram_bytes) = match kind {
            BackingKind::HeapSnapshot => {
                let data = Self::open_heap_snapshot(&file, fingerprint.len)?;
                let loaded_len = data.len() as u64;
                fingerprint.len = loaded_len;
                (BackingInner::HeapSnapshot { data }, loaded_len)
            }
            BackingKind::Mmap => match Self::open_mmap(file, fingerprint.len, config.preload) {
                Ok(mapped) => (mapped, 0),
                Err(_) => {
                    let fallback_file = File::open(path)?;
                    (BackingInner::PagedPread { file: fallback_file }, 0)
                }
            },
            BackingKind::PagedPread => {
                if fingerprint.len > config.available_memory_bytes {
                    os_io::configure_nocache(&file, true);
                }
                (BackingInner::PagedPread { file }, 0)
            }
        };

        Ok(Self {
            path: path.to_path_buf(),
            inner,
            fingerprint,
            live_fingerprint: fingerprint,
            stale: false,
            ram_bytes,
        })
    }

    /// Loads an entire file into a single 1x-RAM `Arc<Vec<u8>>` via positional `pread`
    /// while bypassing/dropping OS page cache (`F_NOCACHE` on macOS, `POSIX_FADV_DONTNEED` on Linux).
    fn open_heap_snapshot(file: &File, file_len: u64) -> Result<Arc<Vec<u8>>> {
        if file_len == 0 {
            return Ok(Arc::new(Vec::new()));
        }
        let len_usize: usize = file_len.try_into()?;
        let mut buf = vec![0u8; len_usize];

        os_io::configure_nocache(file, true);
        let read_res = os_io::read_at_exact_or_eof(file, 0, &mut buf);
        os_io::configure_nocache(file, false);

        let bytes_read = read_res?;
        os_io::drop_file_page_cache(file, bytes_read as u64);
        buf.truncate(bytes_read);
        Ok(Arc::new(buf))
    }

    /// Maps `file` read-only and optionally issues non-blocking OS warmup hints.
    fn open_mmap(file: File, file_len: u64, preload: bool) -> io::Result<BackingInner> {
        let len_usize = usize::try_from(file_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file exceeds address space"))?;
        // SAFETY: Read-only mapping; external truncation is guarded by `guard_before_read()`
        // and `check_freshness()`, which downgrade `Mmap` to `PagedPread` before slice dereference.
        let mmap = unsafe { MmapOptions::new().len(len_usize).map(&file)? };
        if preload {
            os_io::advise_warm_file(&file, 0, file_len);
            // SAFETY: `mmap` is alive and valid for `mmap.len()` bytes.
            unsafe {
                os_io::advise_mmap_willneed(mmap.as_ptr(), mmap.len());
            }
        }
        Ok(BackingInner::Mmap { file, mmap })
    }

    /// Returns the concrete active [`BackingKind`].
    #[inline]
    pub fn backing_kind(&self) -> BackingKind {
        match self.inner {
            BackingInner::HeapSnapshot { .. } => BackingKind::HeapSnapshot,
            BackingInner::Mmap { .. } => BackingKind::Mmap,
            BackingInner::PagedPread { .. } => BackingKind::PagedPread,
        }
    }

    /// Returns the file length tracked by this backing.
    #[inline]
    pub fn file_size(&self) -> u64 {
        self.fingerprint.len
    }

    /// Returns heap RAM bytes committed directly by this backing.
    #[inline]
    pub fn ram_bytes(&self) -> u64 {
        self.ram_bytes
    }

    /// Returns the captured open-time [`FileFingerprint`].
    #[inline]
    pub fn fingerprint(&self) -> &FileFingerprint {
        &self.fingerprint
    }

    /// Returns the most recently observed disk [`FileFingerprint`].
    #[inline]
    pub fn live_fingerprint(&self) -> &FileFingerprint {
        &self.live_fingerprint
    }

    /// Returns whether external mutation or truncation has been detected.
    #[inline]
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// Returns a zero-copy `Arc<Vec<u8>>` clone when backed by `HeapSnapshot`.
    #[inline]
    pub fn shared_snapshot(&self) -> Option<Arc<Vec<u8>>> {
        match &self.inner {
            BackingInner::HeapSnapshot { data } => Some(Arc::clone(data)),
            BackingInner::Mmap { .. } | BackingInner::PagedPread { .. } => None,
        }
    }

    /// Zero-allocation slice borrow for `[offset, offset + len)` when backed by
    /// `HeapSnapshot` or a non-stale `Mmap`. Returns `None` for `PagedPread` or stale `Mmap`.
    #[inline]
    pub fn borrow_slice(&self, offset: u64, len: usize) -> Option<&[u8]> {
        let slice: &[u8] = match &self.inner {
            BackingInner::HeapSnapshot { data } => data.as_slice(),
            BackingInner::Mmap { mmap, .. } if !self.stale => mmap.as_ref(),
            BackingInner::Mmap { .. } | BackingInner::PagedPread { .. } => return None,
        };
        let start = usize::try_from(offset).ok()?;
        if start >= slice.len() {
            return Some(&slice[slice.len()..]);
        }
        let end = start.saturating_add(len).min(slice.len());
        Some(&slice[start..end])
    }

    /// Reads up to `dst.len()` bytes starting at `offset` into `dst` across all 3 modes
    /// with zero heap allocations.
    pub fn read_chunk_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        if let Some(src) = self.borrow_slice(offset, dst.len()) {
            let count = src.len().min(dst.len());
            dst[..count].copy_from_slice(&src[..count]);
            return Ok(count);
        }
        match &self.inner {
            BackingInner::PagedPread { file } | BackingInner::Mmap { file, .. } => {
                Ok(os_io::read_at_exact_or_eof(file, offset, dst)?)
            }
            BackingInner::HeapSnapshot { .. } => Ok(0),
        }
    }

    /// Zero-cost read safety guard invoked before viewport dereferences.
    ///
    /// For `Mmap`, runs `fstat()` on the open descriptor and downgrades to
    /// `PagedPread` if externally truncated (preventing `SIGBUS`).
    /// For `HeapSnapshot` and `PagedPread`, this is a zero-syscall no-op.
    #[inline]
    pub fn guard_before_read(&mut self) -> Result<FreshnessStatus> {
        match self.inner {
            BackingInner::Mmap { .. } => self.check_freshness(),
            BackingInner::HeapSnapshot { .. } | BackingInner::PagedPread { .. } => {
                Ok(FreshnessStatus::Fresh)
            }
        }
    }

    /// Compares live file metadata against the captured [`FileFingerprint`].
    ///
    /// If an `Mmap` backing was truncated externally (`current.len < fingerprint.len`),
    /// immediately marks `stale = true` and downgrades `Mmap` -> `PagedPread` so no
    /// subsequent slice read can trigger `SIGBUS`.
    pub fn check_freshness(&mut self) -> Result<FreshnessStatus> {
        let current = match &self.inner {
            BackingInner::Mmap { file, .. } | BackingInner::PagedPread { file } => {
                FileFingerprint::from_file(file)?
            }
            BackingInner::HeapSnapshot { .. } => {
                let meta = std::fs::metadata(&self.path)?;
                FileFingerprint::from_metadata(&meta)
            }
        };

        self.live_fingerprint = current;

        if current.len < self.fingerprint.len {
            self.stale = true;
            self.downgrade_mmap_to_pread();
            self.fingerprint.len = current.len;
            return Ok(FreshnessStatus::Truncated {
                current_len: current.len,
            });
        }

        if current != self.fingerprint {
            self.stale = true;
            return Ok(FreshnessStatus::Modified {
                current_len: current.len,
            });
        }

        Ok(FreshnessStatus::Fresh)
    }

    /// Safely drops `Mmap` and moves the open [`File`] into `BackingInner::PagedPread`.
    fn downgrade_mmap_to_pread(&mut self) {
        if !matches!(self.inner, BackingInner::Mmap { .. }) {
            return;
        }
        let placeholder = BackingInner::HeapSnapshot {
            data: Arc::new(Vec::new()),
        };
        let old = std::mem::replace(&mut self.inner, placeholder);
        if let BackingInner::Mmap { file, mmap } = old {
            drop(mmap);
            self.inner = BackingInner::PagedPread { file };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_backing_mode_parse_and_kind_labels() {
        assert_eq!(BackingMode::parse("auto"), Some(BackingMode::Auto));
        assert_eq!(BackingMode::parse("SNAPSHOT"), Some(BackingMode::Snapshot));
        assert_eq!(BackingMode::parse("heap"), Some(BackingMode::Snapshot));
        assert_eq!(BackingMode::parse("mmap"), Some(BackingMode::Mmap));
        assert_eq!(BackingMode::parse("pread"), Some(BackingMode::PagedPread));
        assert_eq!(BackingMode::parse("paged"), Some(BackingMode::PagedPread));
        assert_eq!(BackingMode::parse("invalid"), None);

        assert_eq!(BackingKind::HeapSnapshot.as_str(), "snapshot");
        assert_eq!(BackingKind::Mmap.as_str(), "mmap");
        assert_eq!(BackingKind::PagedPread.as_str(), "pread");
        assert_eq!(BackingKind::HeapSnapshot.badge_str(), "HEAP");
        assert_eq!(BackingKind::Mmap.badge_str(), "MMAP");
        assert_eq!(BackingKind::PagedPread.badge_str(), "PREAD");
    }

    #[test]
    fn test_resolve_backing_kind_smart_auto_and_overrides() {
        let cfg = BackingConfig {
            mode: BackingMode::Auto,
            max_memory_bytes: None,
            no_mmap: false,
            preload: false,
            heap_snapshot_threshold: 256 * crate::config::BYTES_PER_MB,
            available_memory_bytes: 8 * crate::config::BYTES_PER_GB,
        };

        // 0-byte always HeapSnapshot
        assert_eq!(resolve_backing_kind(0, &cfg), BackingKind::HeapSnapshot);
        // <= 256 MiB -> HeapSnapshot
        assert_eq!(
            resolve_backing_kind(100 * crate::config::BYTES_PER_MB, &cfg),
            BackingKind::HeapSnapshot
        );
        // > 256 MiB and <= 50% of 8 GiB (4 GiB) -> Mmap
        assert_eq!(
            resolve_backing_kind(crate::config::BYTES_PER_GB, &cfg),
            BackingKind::Mmap
        );
        // > 50% of 8 GiB -> PagedPread
        assert_eq!(
            resolve_backing_kind(6 * crate::config::BYTES_PER_GB, &cfg),
            BackingKind::PagedPread
        );

        // --no-mmap forbids Mmap even when explicit
        let mut no_mmap_cfg = cfg.clone();
        no_mmap_cfg.no_mmap = true;
        assert_eq!(
            resolve_backing_kind(crate::config::BYTES_PER_GB, &no_mmap_cfg),
            BackingKind::PagedPread
        );
        no_mmap_cfg.mode = BackingMode::Mmap;
        assert_eq!(
            resolve_backing_kind(1024, &no_mmap_cfg),
            BackingKind::PagedPread
        );

        // --max-memory constrains snapshot & mmap budget
        let mut capped = cfg.clone();
        capped.max_memory_bytes = Some(64 * crate::config::BYTES_PER_MB);
        assert_eq!(
            resolve_backing_kind(64 * crate::config::BYTES_PER_MB, &capped),
            BackingKind::HeapSnapshot
        );
        assert_eq!(
            resolve_backing_kind(128 * crate::config::BYTES_PER_MB, &capped),
            BackingKind::PagedPread
        );
    }

    #[test]
    fn test_file_backing_all_three_modes_and_empty_file() {
        let base = std::env::temp_dir().join("hexing_backing_modes_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let data_path = base.join("sample.bin");
        let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        {
            let mut f = File::create(&data_path).unwrap();
            f.write_all(payload).unwrap();
        }

        // 1. HeapSnapshot
        let snap_cfg = BackingConfig {
            mode: BackingMode::Snapshot,
            ..Default::default()
        };
        let snap = FileBacking::open(&data_path, &snap_cfg).unwrap();
        assert_eq!(snap.backing_kind(), BackingKind::HeapSnapshot);
        assert_eq!(snap.file_size(), payload.len() as u64);
        assert_eq!(snap.ram_bytes(), payload.len() as u64);
        assert!(snap.shared_snapshot().is_some());
        assert_eq!(snap.borrow_slice(10, 6), Some(&b"ABCDEF"[..]));

        // 2. Mmap (with preload hint)
        let mmap_cfg = BackingConfig {
            mode: BackingMode::Mmap,
            preload: true,
            ..Default::default()
        };
        let mapped = FileBacking::open(&data_path, &mmap_cfg).unwrap();
        assert_eq!(mapped.backing_kind(), BackingKind::Mmap);
        assert_eq!(mapped.ram_bytes(), 0);
        assert!(mapped.shared_snapshot().is_none());
        assert_eq!(mapped.borrow_slice(10, 6), Some(&b"ABCDEF"[..]));

        // 3. PagedPread
        let pread_cfg = BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        };
        let pread = FileBacking::open(&data_path, &pread_cfg).unwrap();
        assert_eq!(pread.backing_kind(), BackingKind::PagedPread);
        assert_eq!(pread.ram_bytes(), 0);
        assert!(pread.borrow_slice(0, 4).is_none());
        let mut scratch = [0u8; 6];
        assert_eq!(pread.read_chunk_at(10, &mut scratch).unwrap(), 6);
        assert_eq!(&scratch, b"ABCDEF");

        // 4. Empty file with --backing mmap safely resolves to HeapSnapshot (no EINVAL)
        let empty_path = base.join("empty.bin");
        File::create(&empty_path).unwrap();
        let empty = FileBacking::open(&empty_path, &mmap_cfg).unwrap();
        assert_eq!(empty.backing_kind(), BackingKind::HeapSnapshot);
        assert_eq!(empty.file_size(), 0);
        assert_eq!(empty.borrow_slice(0, 16), Some(&[][..]));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_guard_before_read_skips_stat_for_heap_snapshot_and_guards_mmap() {
        let path = std::env::temp_dir().join("hexing_backing_guard_test.bin");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&vec![b'A'; 4096]).unwrap();
        }

        // HeapSnapshot: guard_before_read is a zero-syscall no-op even if path is removed.
        let snap_cfg = BackingConfig {
            mode: BackingMode::Snapshot,
            ..Default::default()
        };
        let mut snap = FileBacking::open(&path, &snap_cfg).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(snap.guard_before_read().unwrap(), FreshnessStatus::Fresh);
        assert!(!snap.is_stale());
        assert!(snap.check_freshness().is_err());

        // Mmap: guard_before_read still detects truncation and downgrades safely.
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&vec![b'B'; 4096]).unwrap();
        }
        let mmap_cfg = BackingConfig {
            mode: BackingMode::Mmap,
            ..Default::default()
        };
        let mut mapped = FileBacking::open(&path, &mmap_cfg).unwrap();
        {
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len(64).unwrap();
        }
        assert_eq!(
            mapped.guard_before_read().unwrap(),
            FreshnessStatus::Truncated { current_len: 64 }
        );
        assert_eq!(mapped.backing_kind(), BackingKind::PagedPread);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_mmap_truncation_downgrades_to_pread_without_sigbus() {
        let path = std::env::temp_dir().join("hexing_backing_truncation_test.bin");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&vec![b'X'; 65536]).unwrap();
        }

        let cfg = BackingConfig {
            mode: BackingMode::Mmap,
            ..Default::default()
        };
        let mut backing = FileBacking::open(&path, &cfg).unwrap();
        assert_eq!(backing.backing_kind(), BackingKind::Mmap);
        assert_eq!(backing.check_freshness().unwrap(), FreshnessStatus::Fresh);

        // Externally truncate file while mapped.
        {
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len(128).unwrap();
        }

        let status = backing.check_freshness().unwrap();
        assert_eq!(status, FreshnessStatus::Truncated { current_len: 128 });
        assert!(backing.is_stale());
        assert_eq!(backing.backing_kind(), BackingKind::PagedPread);
        assert_eq!(backing.file_size(), 128);
        assert!(backing.borrow_slice(0, 16).is_none());

        // Safe pread read after downgrade never SIGBUSes.
        let mut buf = [0u8; 256];
        let n = backing.read_chunk_at(0, &mut buf).unwrap();
        assert_eq!(n, 128);
        assert!(buf[..128].iter().all(|&b| b == b'X'));

        let _ = std::fs::remove_file(&path);
    }
}
