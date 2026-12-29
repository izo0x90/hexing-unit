//! 3-mode `FileBacking` abstraction (`HeapSnapshot` | `Mmap` | `PagedPread`),
//! Smart Auto selection policy, O(1) `Send + Sync` [`BackingReadHandle`],
//! and `(len, mtime, dev, ino)` staleness/SIGBUS protection.

use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use memmap2::{Mmap, MmapOptions};

use crate::config::{
    DEFAULT_HEAP_SNAPSHOT_THRESHOLD, DEFAULT_MAX_MEMORY_FALLBACK, DEFAULT_MMAP_RAM_FRACTION,
    DEFAULT_STREAM_CHUNK_BYTES,
};
use crate::{os_io, Error, Result};

/// Half-open byte range `[start, end)` within a backing or slot (`end: None` means EOF).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub start: u64,
    pub end: Option<u64>,
}

impl ByteRange {
    /// Creates an open-ended range `[start, EOF)`.
    #[inline]
    pub const fn from(start: u64) -> Self {
        Self { start, end: None }
    }

    /// Creates a bounded half-open range `[start, end)`.
    #[inline]
    pub const fn bounded(start: u64, end: u64) -> Self {
        Self {
            start,
            end: Some(end),
        }
    }

    /// Clamps this range to `[0, file_len]`, returning `(clamped_start, clamped_end)`
    /// with `clamped_start <= clamped_end <= file_len`.
    #[inline]
    pub fn clamp_to(&self, file_len: u64) -> (u64, u64) {
        let s = self.start.min(file_len);
        let e = self.end.map(|v| v.min(file_len)).unwrap_or(file_len);
        (s, e.max(s))
    }
}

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

    /// Returns a copy refreshed with live OS available RAM when no explicit
    /// `--max-memory` override is set (covers both `Auto` selection and `PagedPread`
    /// `F_NOCACHE` sizing).
    pub fn with_live_available_memory(&self) -> Self {
        let mut cfg = self.clone();
        if cfg.max_memory_bytes.is_none()
            && matches!(cfg.mode, BackingMode::Auto | BackingMode::PagedPread)
        {
            cfg.available_memory_bytes =
                os_io::available_memory_bytes().unwrap_or(DEFAULT_MAX_MEMORY_FALLBACK);
        }
        cfg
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

/// File identity snapshot (`len`, `mtime`, plus Unix `(dev, ino)` when available)
/// captured at open time to detect external mutation, truncation, or atomic replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    pub len: u64,
    pub mtime_secs: Option<i64>,
    pub mtime_nanos: u32,
    pub dev_ino: Option<(u64, u64)>,
}

impl FileFingerprint {
    /// Extracts length, Unix epoch modification time, and `(dev, ino)` from [`Metadata`].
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
        #[cfg(unix)]
        let dev_ino = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let dev_ino = None;

        Self {
            len,
            mtime_secs,
            mtime_nanos,
            dev_ino,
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
    HeapSnapshot {
        data: Arc<Vec<u8>>,
    },
    Mmap {
        file: Arc<File>,
        mmap: Arc<Mmap>,
        revoked: Arc<AtomicBool>,
    },
    PagedPread {
        file: Arc<File>,
    },
}

#[derive(Clone)]
enum ReadHandleInner {
    Heap(Arc<Vec<u8>>),
    Mmap {
        file: Arc<File>,
        mmap: Arc<Mmap>,
        mapped_len: u64,
        revoked: Arc<AtomicBool>,
    },
    Pread {
        file: Arc<File>,
        file_len: u64,
        evict_page_cache: bool,
    },
}

/// O(1) cloneable, `Send + Sync` read-only handle over any [`FileBacking`] variant.
///
/// Shares an `Arc<AtomicBool>` revocation flag with the parent `FileBacking` so
/// cross-thread truncation detection immediately revokes `Mmap` dereferences.
#[derive(Clone)]
pub struct BackingReadHandle {
    inner: ReadHandleInner,
}

impl BackingReadHandle {
    /// Wraps an owned `Arc<Vec<u8>>` slice (used by legacy fallback and unit tests).
    pub fn from_shared_bytes(data: Arc<Vec<u8>>) -> Self {
        Self {
            inner: ReadHandleInner::Heap(data),
        }
    }

    /// Returns the total byte length of the backing exposed by this handle.
    #[inline]
    pub fn file_size(&self) -> u64 {
        match &self.inner {
            ReadHandleInner::Heap(data) => data.len() as u64,
            ReadHandleInner::Mmap { mapped_len, .. } => *mapped_len,
            ReadHandleInner::Pread { file_len, .. } => *file_len,
        }
    }

    /// Refreshes `file_size()` via `fstat` for `Pread`/`Mmap` handles (used on
    /// mid-scan truncation during backward `PagedPread` scans).
    pub fn refresh_file_size(&mut self) -> Result<u64> {
        match &mut self.inner {
            ReadHandleInner::Heap(data) => Ok(data.len() as u64),
            ReadHandleInner::Pread { file, file_len, .. } => {
                let current = FileFingerprint::from_file(file)?;
                *file_len = current.len;
                Ok(current.len)
            }
            ReadHandleInner::Mmap { .. } => {
                self.guard_before_read()?;
                Ok(self.file_size())
            }
        }
    }

    /// Shared (`&self`) `SIGBUS` guard that probes live `fstat` on `Mmap` handles and
    /// sets the shared `revoked` flag on truncation or `fstat` error without requiring `&mut self`.
    #[inline]
    pub fn guard_before_read_shared(&self) -> Result<FreshnessStatus> {
        let ReadHandleInner::Mmap {
            file,
            mapped_len,
            revoked,
            ..
        } = &self.inner
        else {
            return Ok(FreshnessStatus::Fresh);
        };
        if revoked.load(Ordering::Acquire) {
            let current_len = FileFingerprint::from_file(file)
                .map(|fp| fp.len)
                .unwrap_or(*mapped_len);
            return Ok(FreshnessStatus::Truncated { current_len });
        }
        match FileFingerprint::from_file(file) {
            Ok(current) if current.len < *mapped_len => {
                revoked.store(true, Ordering::Release);
                Ok(FreshnessStatus::Truncated {
                    current_len: current.len,
                })
            }
            Ok(_) => Ok(FreshnessStatus::Fresh),
            Err(err) => {
                revoked.store(true, Ordering::Release);
                Err(err.into())
            }
        }
    }

    /// Guards an `Mmap` read handle against external file truncation or `fstat` failure
    /// before slice dereference, downgrading the handle in place to `Pread` and setting
    /// the shared revocation flag to prevent `SIGBUS` across all clones.
    #[inline]
    pub fn guard_before_read(&mut self) -> Result<FreshnessStatus> {
        let status = match self.guard_before_read_shared() {
            Ok(FreshnessStatus::Fresh) => return Ok(FreshnessStatus::Fresh),
            Ok(trunc) => Ok(trunc),
            Err(err) => Err(err),
        };
        if let ReadHandleInner::Mmap {
            file, mapped_len, ..
        } = &self.inner
        {
            let new_len = match &status {
                Ok(FreshnessStatus::Truncated { current_len }) => *current_len,
                _ => *mapped_len,
            };
            self.inner = ReadHandleInner::Pread {
                file: Arc::clone(file),
                file_len: new_len,
                evict_page_cache: true,
            };
        }
        status
    }

    /// Returns `true` when both handles reference the exact same underlying buffer or
    /// open OS file (`Arc::ptr_eq` fast path plus Unix `(dev, ino)` equality).
    pub fn same_underlying_file(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (ReadHandleInner::Heap(a), ReadHandleInner::Heap(b)) => Arc::ptr_eq(a, b),
            (
                ReadHandleInner::Mmap { file: a, .. } | ReadHandleInner::Pread { file: a, .. },
                ReadHandleInner::Mmap { file: b, .. } | ReadHandleInner::Pread { file: b, .. },
            ) => {
                if Arc::ptr_eq(a, b) {
                    return true;
                }
                let id_a = FileFingerprint::from_file(a).ok().and_then(|fp| fp.dev_ino);
                let id_b = FileFingerprint::from_file(b).ok().and_then(|fp| fp.dev_ino);
                id_a.is_some() && id_a == id_b
            }
            _ => false,
        }
    }

    /// Issues a best-effort OS sequential-read hint for `[offset, offset + len)`
    /// (intended to be called once up front for forward scans, not per-chunk).
    pub fn advise_sequential_range(&self, offset: u64, len: u64) {
        if len == 0 {
            return;
        }
        match &self.inner {
            ReadHandleInner::Heap(_) => {}
            ReadHandleInner::Mmap { mmap, revoked, .. } if !revoked.load(Ordering::Acquire) => {
                if let Ok(start) = usize::try_from(offset) {
                    if start < mmap.len() {
                        let avail = mmap.len().saturating_sub(start);
                        let clamped_len = (len.min(usize::MAX as u64) as usize).min(avail);
                        // SAFETY: `mmap` is a live read-only mapping for `&self`, and
                        // `start + clamped_len <= mmap.len()`.
                        unsafe {
                            os_io::advise_mmap_sequential(mmap.as_ptr().add(start), clamped_len);
                        }
                    }
                }
            }
            ReadHandleInner::Mmap { .. } => {}
            ReadHandleInner::Pread { file, .. } => {
                os_io::configure_sequential(file, offset, len);
            }
        }
    }

    /// Resets `Mmap` / `Pread` read-ahead advice back to normal after a forward scan.
    pub fn advise_normal_range(&self, offset: u64, len: u64) {
        if len == 0 {
            return;
        }
        match &self.inner {
            ReadHandleInner::Heap(_) => {}
            ReadHandleInner::Mmap { mmap, revoked, .. } if !revoked.load(Ordering::Acquire) => {
                if let Ok(start) = usize::try_from(offset) {
                    if start < mmap.len() {
                        let avail = mmap.len().saturating_sub(start);
                        let clamped_len = (len.min(usize::MAX as u64) as usize).min(avail);
                        // SAFETY: `mmap` is a live read-only mapping for `&self`, and
                        // `start + clamped_len <= mmap.len()`.
                        unsafe {
                            os_io::advise_mmap_normal(mmap.as_ptr().add(start), clamped_len);
                        }
                    }
                }
            }
            ReadHandleInner::Mmap { .. } => {}
            ReadHandleInner::Pread { file, .. } => {
                os_io::configure_normal(file, offset, len);
            }
        }
    }

    /// Best-effort Linux `POSIX_FADV_DONTNEED` for an already-scanned `PagedPread`
    /// range so multi-GB streaming scans do not pollute the OS page cache.
    pub fn drop_page_cache_range(&self, offset: u64, len: u64) {
        if let ReadHandleInner::Pread {
            file,
            evict_page_cache: true,
            ..
        } = &self.inner
        {
            os_io::drop_file_page_cache_range(file, offset, len);
        }
    }

    /// Borrows the complete zero-copy byte slice for `Heap` or non-revoked `Mmap`.
    /// Returns `None` for `Pread` or revoked `Mmap`.
    #[inline]
    pub fn borrow_direct_slice(&self) -> Option<&[u8]> {
        match &self.inner {
            ReadHandleInner::Heap(data) => Some(data.as_slice()),
            ReadHandleInner::Mmap { mmap, revoked, .. } if !revoked.load(Ordering::Acquire) => {
                Some(mmap.as_ref())
            }
            ReadHandleInner::Mmap { .. } | ReadHandleInner::Pread { .. } => None,
        }
    }

    /// Reads up to `dst.len()` bytes starting at `offset` without mutating file cursors.
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() {
            return Ok(0);
        }
        if let Some(slice) = self.borrow_direct_slice() {
            let Ok(start) = usize::try_from(offset) else {
                return Ok(0);
            };
            if start >= slice.len() {
                return Ok(0);
            }
            let count = slice.len().saturating_sub(start).min(dst.len());
            dst[..count].copy_from_slice(&slice[start..start + count]);
            return Ok(count);
        }
        match &self.inner {
            ReadHandleInner::Pread { file, .. } | ReadHandleInner::Mmap { file, .. } => {
                Ok(os_io::read_at_exact_or_eof(file, offset, dst)?)
            }
            ReadHandleInner::Heap(_) => Ok(0),
        }
    }

    /// `SIGBUS`-guarded positional read over `&self`: checks `Mmap` truncation via
    /// [`Self::guard_before_read_shared`] before reading, falling back to `pread` if revoked.
    pub fn read_at_guarded(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if let ReadHandleInner::Mmap { revoked, .. } = &self.inner
            && !revoked.load(Ordering::Acquire)
        {
            self.guard_before_read_shared()?;
        }
        self.read_at(offset, dst)
    }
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

fn is_oom_or_addr_overflow(err: &Error) -> bool {
    match err {
        Error::OverflowDevBadAtMath(_) => true,
        Error::FileReadFailed(io_err) => io_err.kind() == io::ErrorKind::OutOfMemory,
        _ => false,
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
    synthetic: bool,
    ram_bytes: u64,
    evict_pread_page_cache: bool,
}

impl FileBacking {
    /// Creates an in-memory synthetic backing for derived slots (e.g., decompressed or
    /// decrypted streams produced by transform plugins) without requiring a file on disk.
    pub fn from_memory_bytes(virtual_path: PathBuf, data: Arc<Vec<u8>>) -> Self {
        let len = data.len() as u64;
        let fingerprint = FileFingerprint {
            len,
            mtime_secs: None,
            mtime_nanos: 0,
            dev_ino: None,
        };
        Self {
            path: virtual_path,
            inner: BackingInner::HeapSnapshot { data },
            fingerprint,
            live_fingerprint: fingerprint,
            stale: false,
            synthetic: true,
            ram_bytes: len,
            evict_pread_page_cache: false,
        }
    }

    /// Opens `path` using the resolved [`BackingKind`], re-probing live available RAM
    /// once when no explicit `--max-memory` override is set.
    pub fn open(path: &Path, config: &BackingConfig) -> Result<Self> {
        let effective_cfg = config.with_live_available_memory();
        Self::open_with_resolved_config(path, &effective_cfg)
    }

    /// Opens `path` deterministically using an already-resolved [`BackingConfig`]
    /// (avoids double OS RAM probes when called from `SlotManager`).
    pub fn open_with_resolved_config(path: &Path, effective_cfg: &BackingConfig) -> Result<Self> {
        let file = Arc::new(os_io::open_regular_file_readonly(path)?);
        let mut fingerprint = FileFingerprint::from_file(&file)?;
        let kind = resolve_backing_kind(fingerprint.len, effective_cfg);
        let exceed_budget = fingerprint.len > effective_cfg.effective_memory_budget();

        let (inner, ram_bytes, evict_pread_page_cache) = match kind {
            BackingKind::HeapSnapshot => match Self::open_heap_snapshot(&file, fingerprint.len) {
                Ok(data) => {
                    let loaded_len = data.len() as u64;
                    fingerprint.len = loaded_len;
                    (BackingInner::HeapSnapshot { data }, loaded_len, false)
                }
                Err(err)
                    if effective_cfg.mode == BackingMode::Auto
                        && is_oom_or_addr_overflow(&err) =>
                {
                    if exceed_budget {
                        os_io::configure_nocache(&file, true);
                    }
                    (BackingInner::PagedPread { file }, 0, exceed_budget)
                }
                Err(err) => return Err(err),
            },
            BackingKind::Mmap => {
                match Self::open_mmap(Arc::clone(&file), fingerprint.len, effective_cfg.preload) {
                    Ok(mapped) => (mapped, 0, exceed_budget),
                    Err(_) => {
                        if exceed_budget {
                            os_io::configure_nocache(&file, true);
                        }
                        (BackingInner::PagedPread { file }, 0, exceed_budget)
                    }
                }
            }
            BackingKind::PagedPread => {
                if exceed_budget {
                    os_io::configure_nocache(&file, true);
                }
                (BackingInner::PagedPread { file }, 0, exceed_budget)
            }
        };

        Ok(Self {
            path: path.to_path_buf(),
            inner,
            fingerprint,
            live_fingerprint: fingerprint,
            stale: false,
            synthetic: false,
            ram_bytes,
            evict_pread_page_cache,
        })
    }

    /// Loads an entire file into a single 1x-RAM `Arc<Vec<u8>>` via fallible
    /// `try_alloc_zeroed_vec` + positional `pread`, bypassing/dropping OS page cache.
    fn open_heap_snapshot(file: &File, file_len: u64) -> Result<Arc<Vec<u8>>> {
        if file_len == 0 {
            return Ok(Arc::new(Vec::new()));
        }
        let len_usize: usize = file_len.try_into()?;
        let mut buf = os_io::try_alloc_zeroed_vec(len_usize)?;

        os_io::configure_nocache(file, true);
        let read_res = os_io::read_at_exact_or_eof(file, 0, &mut buf);
        os_io::configure_nocache(file, false);

        let bytes_read = read_res?;
        os_io::drop_file_page_cache(file, bytes_read as u64);
        if bytes_read < len_usize {
            buf.truncate(bytes_read);
            buf.shrink_to_fit();
        }
        Ok(Arc::new(buf))
    }

    /// Maps `file` read-only and optionally warms an initial non-blocking window.
    fn open_mmap(file: Arc<File>, file_len: u64, preload: bool) -> io::Result<BackingInner> {
        let len_usize = usize::try_from(file_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file exceeds address space"))?;
        // SAFETY: Read-only mapping; external truncation is guarded by `guard_before_read()`
        // and `check_freshness()`, which downgrade `Mmap` to `PagedPread` before slice dereference.
        let mmap = unsafe { MmapOptions::new().len(len_usize).map(&*file)? };
        if preload && !mmap.is_empty() {
            let warm_len = mmap.len().min(DEFAULT_STREAM_CHUNK_BYTES);
            // SAFETY: `mmap` is alive and valid for `warm_len <= mmap.len()` bytes.
            unsafe {
                os_io::advise_mmap_willneed(mmap.as_ptr(), warm_len);
            }
        }
        Ok(BackingInner::Mmap {
            file,
            mmap: Arc::new(mmap),
            revoked: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Returns an O(1) `Send + Sync` [`BackingReadHandle`] for streaming search threads.
    pub fn read_handle(&self) -> BackingReadHandle {
        let inner = match &self.inner {
            BackingInner::HeapSnapshot { data } => ReadHandleInner::Heap(Arc::clone(data)),
            BackingInner::Mmap {
                file,
                mmap,
                revoked,
            } if !self.stale && !revoked.load(Ordering::Acquire) => ReadHandleInner::Mmap {
                file: Arc::clone(file),
                mmap: Arc::clone(mmap),
                mapped_len: self.fingerprint.len,
                revoked: Arc::clone(revoked),
            },
            BackingInner::Mmap { file, .. } | BackingInner::PagedPread { file } => {
                ReadHandleInner::Pread {
                    file: Arc::clone(file),
                    file_len: self.fingerprint.len,
                    evict_page_cache: self.evict_pread_page_cache,
                }
            }
        };
        BackingReadHandle { inner }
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

    /// Returns true if this backing is an in-memory synthetic derived stream.
    #[inline]
    pub fn is_synthetic(&self) -> bool {
        self.synthetic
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

    /// Probes the current disk [`FileFingerprint`] via `fstat()` on the open descriptor
    /// for `Mmap` and `PagedPread` backings; returns `Ok(None)` for `HeapSnapshot`.
    pub fn probe_disk_fingerprint(&self) -> Result<Option<FileFingerprint>> {
        match &self.inner {
            BackingInner::HeapSnapshot { .. } => Ok(None),
            BackingInner::Mmap { file, .. } | BackingInner::PagedPread { file } => {
                Ok(Some(FileFingerprint::from_file(file)?))
            }
        }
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
    /// `HeapSnapshot` or a non-stale, non-revoked `Mmap`. Returns `None` for `PagedPread`.
    #[inline]
    pub fn borrow_slice(&self, offset: u64, len: usize) -> Option<&[u8]> {
        let slice: &[u8] = match &self.inner {
            BackingInner::HeapSnapshot { data } => data.as_slice(),
            BackingInner::Mmap { mmap, revoked, .. }
                if !self.stale && !revoked.load(Ordering::Acquire) =>
            {
                mmap.as_ref()
            }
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
    /// `PagedPread` on truncation, modification, or `fstat` failure (preventing `SIGBUS`).
    /// For `HeapSnapshot` and `PagedPread`, this is a zero-syscall no-op.
    #[inline]
    pub fn guard_before_read(&mut self) -> Result<FreshnessStatus> {
        match self.inner {
            BackingInner::Mmap { .. } => match self.check_freshness() {
                Ok(status) => Ok(status),
                Err(err) => {
                    self.stale = true;
                    self.downgrade_mmap_to_pread();
                    Err(err)
                }
            },
            BackingInner::HeapSnapshot { .. } | BackingInner::PagedPread { .. } => {
                Ok(FreshnessStatus::Fresh)
            }
        }
    }

    fn probe_live_fingerprint(&mut self) -> Result<(FileFingerprint, bool)> {
        let was_revoked = matches!(
            &self.inner,
            BackingInner::Mmap { revoked, .. } if revoked.load(Ordering::Acquire)
        );
        if was_revoked {
            self.stale = true;
            self.downgrade_mmap_to_pread();
        }
        let current = match &self.inner {
            BackingInner::Mmap { file, .. } => match FileFingerprint::from_file(file) {
                Ok(fp) => fp,
                Err(err) => {
                    self.stale = true;
                    self.downgrade_mmap_to_pread();
                    return Err(err.into());
                }
            },
            BackingInner::PagedPread { file } => FileFingerprint::from_file(file)?,
            BackingInner::HeapSnapshot { .. } => {
                let meta = match std::fs::metadata(&self.path) {
                    Ok(m) => m,
                    Err(err) => {
                        self.stale = true;
                        return Err(err.into());
                    }
                };
                FileFingerprint::from_metadata(&meta)
            }
        };
        Ok((current, was_revoked))
    }

    /// Compares live file metadata against the captured [`FileFingerprint`].
    ///
    /// Synthetic derived backings have no on-disk file and always return [`FreshnessStatus::Fresh`].
    pub fn check_freshness(&mut self) -> Result<FreshnessStatus> {
        if self.synthetic {
            return Ok(FreshnessStatus::Fresh);
        }
        let is_snapshot = matches!(self.inner, BackingInner::HeapSnapshot { .. });
        let (current, was_revoked) = self.probe_live_fingerprint()?;

        let path_replaced = if !is_snapshot {
            match std::fs::metadata(&self.path) {
                Ok(path_meta) => {
                    let path_fp = FileFingerprint::from_metadata(&path_meta);
                    self.fingerprint.dev_ino.is_some() && path_fp.dev_ino != self.fingerprint.dev_ino
                }
                Err(_) => true,
            }
        } else {
            false
        };

        self.live_fingerprint = current;

        if current.len < self.fingerprint.len {
            self.stale = true;
            if !is_snapshot {
                self.downgrade_mmap_to_pread();
                self.fingerprint.len = current.len;
            }
            return Ok(FreshnessStatus::Truncated {
                current_len: current.len,
            });
        }

        if current != self.fingerprint || path_replaced || was_revoked {
            self.stale = true;
            if !is_snapshot {
                self.downgrade_mmap_to_pread();
                self.fingerprint.len = current.len;
            }
            return Ok(FreshnessStatus::Modified {
                current_len: current.len,
            });
        }

        Ok(FreshnessStatus::Fresh)
    }

    /// Safely revokes and drops `Mmap`, moving the open [`File`] into `BackingInner::PagedPread`.
    fn downgrade_mmap_to_pread(&mut self) {
        if !matches!(self.inner, BackingInner::Mmap { .. }) {
            return;
        }
        let placeholder = BackingInner::HeapSnapshot {
            data: Arc::new(Vec::new()),
        };
        let old = std::mem::replace(&mut self.inner, placeholder);
        if let BackingInner::Mmap {
            file,
            mmap,
            revoked,
        } = old
        {
            revoked.store(true, Ordering::Release);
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

        assert_eq!(resolve_backing_kind(0, &cfg), BackingKind::HeapSnapshot);
        assert_eq!(
            resolve_backing_kind(100 * crate::config::BYTES_PER_MB, &cfg),
            BackingKind::HeapSnapshot
        );
        assert_eq!(
            resolve_backing_kind(crate::config::BYTES_PER_GB, &cfg),
            BackingKind::Mmap
        );
        assert_eq!(
            resolve_backing_kind(6 * crate::config::BYTES_PER_GB, &cfg),
            BackingKind::PagedPread
        );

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

        let empty_path = base.join("empty.bin");
        File::create(&empty_path).unwrap();
        let empty = FileBacking::open(&empty_path, &mmap_cfg).unwrap();
        assert_eq!(empty.backing_kind(), BackingKind::HeapSnapshot);
        assert_eq!(empty.file_size(), 0);
        assert_eq!(empty.borrow_slice(0, 16), Some(&[][..]));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_read_handle_all_modes_and_mmap_truncation_downgrade() {
        let path = std::env::temp_dir().join("hexing_backing_read_handle_test.bin");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&vec![b'Z'; 8192]).unwrap();
        }

        let snap = FileBacking::open(
            &path,
            &BackingConfig {
                mode: BackingMode::Snapshot,
                ..Default::default()
            },
        )
        .unwrap();
        let snap_handle = snap.read_handle();
        assert_eq!(snap_handle.file_size(), 8192);
        assert_eq!(snap_handle.borrow_direct_slice().unwrap().len(), 8192);

        let pread = FileBacking::open(
            &path,
            &BackingConfig {
                mode: BackingMode::PagedPread,
                ..Default::default()
            },
        )
        .unwrap();
        let pread_handle = pread.read_handle();
        assert!(pread_handle.borrow_direct_slice().is_none());
        let mut buf = [0u8; 16];
        assert_eq!(pread_handle.read_at(4096, &mut buf).unwrap(), 16);
        assert!(buf.iter().all(|&b| b == b'Z'));

        let mapped = FileBacking::open(
            &path,
            &BackingConfig {
                mode: BackingMode::Mmap,
                ..Default::default()
            },
        )
        .unwrap();
        let mut mmap_handle = mapped.read_handle();
        let sibling_handle = mapped.read_handle();
        assert!(mmap_handle.borrow_direct_slice().is_some());
        assert!(mmap_handle.same_underlying_file(&sibling_handle));
        assert!(mmap_handle.same_underlying_file(&pread_handle));
        mmap_handle.advise_sequential_range(0, 4096);
        mmap_handle.advise_normal_range(0, 4096);

        {
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_len(64).unwrap();
        }
        assert_eq!(
            mmap_handle.guard_before_read().unwrap(),
            FreshnessStatus::Truncated { current_len: 64 }
        );
        assert!(mmap_handle.borrow_direct_slice().is_none());
        assert!(sibling_handle.borrow_direct_slice().is_none());
        assert_eq!(mmap_handle.file_size(), 64);
        let mut after = [0u8; 128];
        assert_eq!(mmap_handle.read_at_guarded(0, &mut after).unwrap(), 64);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_open_heap_snapshot_returns_oom_error_instead_of_panicking() {
        let path = std::env::temp_dir().join("hexing_backing_oom_test.bin");
        File::create(&path).unwrap();
        let file = File::open(&path).unwrap();

        let err = FileBacking::open_heap_snapshot(&file, usize::MAX as u64).unwrap_err();
        assert!(is_oom_or_addr_overflow(&err));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_guard_before_read_skips_stat_for_heap_snapshot_and_guards_mmap() {
        let path = std::env::temp_dir().join("hexing_backing_guard_test.bin");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(&vec![b'A'; 4096]).unwrap();
        }

        let snap_cfg = BackingConfig {
            mode: BackingMode::Snapshot,
            ..Default::default()
        };
        let mut snap = FileBacking::open(&path, &snap_cfg).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(snap.guard_before_read().unwrap(), FreshnessStatus::Fresh);
        assert!(!snap.is_stale());
        assert!(snap.check_freshness().is_err());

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

        let mut buf = [0u8; 256];
        let n = backing.read_chunk_at(0, &mut buf).unwrap();
        assert_eq!(n, 128);
        assert!(buf[..128].iter().all(|&b| b == b'X'));

        let _ = std::fs::remove_file(&path);
    }
}
