//! Cross-platform OS I/O hint and positional-read shim (Linux + macOS/Apple Silicon).
//!
//! Encapsulates all `unsafe` libc syscall wrappers (`sysconf`, `posix_fadvise`,
//! `fcntl(F_RDADVISE / F_NOCACHE / F_RDAHEAD)`, and `madvise`), live available-RAM
//! probing, OOM-safe byte-buffer allocation, and non-blocking regular-file opening in
//! one auditable, zero-internal-dependency leaf module.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use sysinfo::System;

use crate::config::DEFAULT_FALLBACK_PAGE_SIZE;
#[cfg(target_os = "macos")]
use crate::config::DEFAULT_RDADVISE_MAX_CHUNK;

static CACHED_PAGE_SIZE: OnceLock<usize> = OnceLock::new();

/// Returns the OS virtual memory page size at runtime (4 KiB on Linux x86_64,
/// 16 KiB on Apple Silicon), cached in a `OnceLock`.
pub fn page_size() -> usize {
    *CACHED_PAGE_SIZE.get_or_init(|| {
        #[cfg(unix)]
        {
            // SAFETY: `sysconf(_SC_PAGESIZE)` is a thread-safe read-only query.
            let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if raw > 0 {
                return raw as usize;
            }
        }
        DEFAULT_FALLBACK_PAGE_SIZE
    })
}

/// Rounds `offset` downward to the nearest runtime OS page boundary
/// (4 KiB on Linux x86_64, 16 KiB on Apple Silicon).
pub fn page_align_down(offset: u64) -> u64 {
    let ps = page_size() as u64;
    if ps.is_power_of_two() {
        offset & !(ps - 1)
    } else {
        offset - (offset % ps.max(1))
    }
}

/// Queries live available system RAM across platforms (Linux/macOS/Windows).
/// Returns `None` if the OS reports zero or cannot be queried, leaving fallback
/// policy to the caller.
pub fn available_memory_bytes() -> Option<u64> {
    let mut sys = System::new();
    sys.refresh_memory();
    let avail = sys.available_memory();
    if avail > 0 {
        Some(avail)
    } else {
        None
    }
}

/// Fallibly allocates a zero-initialized `Vec<u8>` of exact length `len`, returning
/// `io::ErrorKind::OutOfMemory` instead of aborting the process if allocation fails.
pub fn try_alloc_zeroed_vec(len: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    if len == 0 {
        return Ok(buf);
    }
    buf.try_reserve_exact(len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::OutOfMemory,
            format!("Failed to allocate {} bytes", len),
        )
    })?;
    buf.resize(len, 0);
    Ok(buf)
}

/// Fallibly resizes a reusable `Vec<u8>` to `target_len` zero-filled bytes without
/// panicking on OOM, preserving existing capacity when `buf.len() >= target_len`.
pub fn try_resize_zeroed_vec(buf: &mut Vec<u8>, target_len: usize) -> io::Result<()> {
    if buf.len() < target_len {
        let needed = target_len.saturating_sub(buf.len());
        buf.try_reserve(needed).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!("Failed to grow buffer to {} bytes", target_len),
            )
        })?;
        buf.resize(target_len, 0);
    }
    Ok(())
}

/// Opens `path` read-only without blocking on FIFOs (`O_NONBLOCK` on Unix) and
/// verifies via `fstat` that the opened descriptor is a regular file (rejecting
/// directories, named pipes, sockets, and character/block devices).
pub fn open_regular_file_readonly(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Path is not a regular file: {}", path.display()),
        ));
    }
    Ok(file)
}

/// Issues a best-effort non-blocking OS read-ahead warmup hint for `[offset, offset + len)`.
///
/// - macOS: chunked `fcntl(F_RDADVISE)` capped at 512 MiB per call.
/// - Linux: `posix_fadvise(POSIX_FADV_WILLNEED)`.
/// - Other targets: no-op.
pub fn advise_warm_file(file: &File, offset: u64, len: u64) {
    if len == 0 {
        return;
    }

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        let mut cursor = offset;
        let mut remaining = len;
        while remaining > 0 {
            let step = remaining.min(DEFAULT_RDADVISE_MAX_CHUNK as u64);
            let radv = libc::radvisory {
                ra_offset: cursor as libc::off_t,
                ra_count: step as libc::c_int,
            };
            // SAFETY: `fd` is a valid open file descriptor borrowed from `file`,
            // and `radv` is a properly initialized `libc::radvisory` struct.
            let _ = unsafe { libc::fcntl(fd, libc::F_RDADVISE, &radv) };
            cursor = cursor.saturating_add(step);
            remaining = remaining.saturating_sub(step);
        }
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open file descriptor; `posix_fadvise` is advisory-only.
        let _ = unsafe {
            libc::posix_fadvise(
                fd,
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_WILLNEED,
            )
        };
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (file, offset);
    }
}

/// Shared page-aligned `madvise` helper for live memory mappings.
///
/// # Safety
/// Caller must ensure `ptr..ptr + len` refers to a live memory mapping.
#[cfg(unix)]
unsafe fn advise_mmap_with(ptr: *const u8, len: usize, advice: libc::c_int) {
    if len == 0 || ptr.is_null() {
        return;
    }
    let ps = page_size();
    let addr = ptr as usize;
    let aligned_addr = addr & !(ps - 1);
    let delta = addr - aligned_addr;
    let aligned_len = len.saturating_add(delta);
    // SAFETY: Caller guarantees the mapping is live; pointer is page-aligned down
    // to `page_size()` as required by POSIX `madvise`.
    let _ = unsafe { libc::madvise(aligned_addr as *mut libc::c_void, aligned_len, advice) };
}

/// Issues a best-effort page-aligned `madvise(MADV_WILLNEED)` hint on `[ptr, ptr + len)`.
///
/// # Safety
/// Caller must ensure `ptr..ptr + len` refers to a live memory mapping.
pub unsafe fn advise_mmap_willneed(ptr: *const u8, len: usize) {
    #[cfg(unix)]
    {
        // SAFETY: Forwarded directly from caller's live-mapping precondition.
        unsafe { advise_mmap_with(ptr, len, libc::MADV_WILLNEED) };
    }
    #[cfg(not(unix))]
    {
        let _ = (ptr, len);
    }
}

/// Issues a best-effort page-aligned `madvise(MADV_SEQUENTIAL)` hint on `[ptr, ptr + len)`
/// so forward streaming scans read ahead aggressively and release behind-cursor pages promptly.
///
/// # Safety
/// Caller must ensure `ptr..ptr + len` refers to a live memory mapping.
pub unsafe fn advise_mmap_sequential(ptr: *const u8, len: usize) {
    #[cfg(unix)]
    {
        // SAFETY: Forwarded directly from caller's live-mapping precondition.
        unsafe { advise_mmap_with(ptr, len, libc::MADV_SEQUENTIAL) };
    }
    #[cfg(not(unix))]
    {
        let _ = (ptr, len);
    }
}

/// Resets a live memory mapping range back to `madvise(MADV_NORMAL)` after a sequential scan.
///
/// # Safety
/// Caller must ensure `ptr..ptr + len` refers to a live memory mapping.
pub unsafe fn advise_mmap_normal(ptr: *const u8, len: usize) {
    #[cfg(unix)]
    {
        // SAFETY: Forwarded directly from caller's live-mapping precondition.
        unsafe { advise_mmap_with(ptr, len, libc::MADV_NORMAL) };
    }
    #[cfg(not(unix))]
    {
        let _ = (ptr, len);
    }
}

/// Releases OS page-cache pages for `[offset, offset + len)` on Linux (`POSIX_FADV_DONTNEED`)
/// so `HeapSnapshot` loading and giant `PagedPread` streaming scans avoid polluting OS page cache.
/// No-op on macOS, where [`configure_nocache`] prevents caching during `pread`.
pub fn drop_file_page_cache_range(file: &File, offset: u64, len: u64) {
    if len == 0 {
        return;
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open file descriptor; `POSIX_FADV_DONTNEED` is advisory-only.
        let _ = unsafe {
            libc::posix_fadvise(
                fd,
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_DONTNEED,
            )
        };
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset);
    }
}

/// Releases OS page-cache pages for `[0, len)` on Linux (`POSIX_FADV_DONTNEED`).
pub fn drop_file_page_cache(file: &File, len: u64) {
    drop_file_page_cache_range(file, 0, len);
}

/// Toggles OS page-cache bypass on `file` (`fcntl(F_NOCACHE, 1/0)` on macOS) to keep
/// `HeapSnapshot` loading at 1x RAM and avoid UBC/VM-compressor thrashing on giant `PagedPread`.
pub fn configure_nocache(file: &File, enable: bool) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        let flag: libc::c_int = i32::from(enable);
        // SAFETY: `fd` is a valid open file descriptor; `F_NOCACHE` takes an integer flag.
        let _ = unsafe { libc::fcntl(fd, libc::F_NOCACHE, flag) };
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (file, enable);
    }
}

/// Hints sequential forward streaming access on `[offset, offset + len)`
/// (`POSIX_FADV_SEQUENTIAL` on Linux, `F_RDAHEAD` on macOS).
pub fn configure_sequential(file: &File, offset: u64, len: u64) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open file descriptor; `POSIX_FADV_SEQUENTIAL` is advisory-only.
        let _ = unsafe {
            libc::posix_fadvise(
                fd,
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_SEQUENTIAL,
            )
        };
    }

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        let _ = (offset, len);
        // SAFETY: `fd` is a valid open file descriptor; `F_RDAHEAD` enables kernel read-ahead.
        let _ = unsafe { libc::fcntl(fd, libc::F_RDAHEAD, 1 as libc::c_int) };
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (file, offset, len);
    }
}

/// Resets sequential forward streaming access hint back to normal on `[offset, offset + len)`
/// (`POSIX_FADV_NORMAL` on Linux).
pub fn configure_normal(file: &File, offset: u64, len: u64) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open file descriptor; `POSIX_FADV_NORMAL` is advisory-only.
        let _ = unsafe {
            libc::posix_fadvise(
                fd,
                offset as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_NORMAL,
            )
        };
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (file, offset, len);
    }
}

/// Thread-safe positional read (Unix `pread` via `FileExt::read_at`) that loops across
/// partial reads and `EINTR` until `buf` is filled or EOF is reached, without mutating
/// the shared file seek cursor.
pub fn read_at_exact_or_eof(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;

    let mut total = 0usize;
    while total < buf.len() {
        let pos = offset.saturating_add(total as u64);
        #[cfg(unix)]
        let step = file.read_at(&mut buf[total..], pos);
        #[cfg(windows)]
        let step = file.seek_read(&mut buf[total..], pos);

        match step {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, SeekFrom, Write};

    #[test]
    fn test_page_size_is_valid_power_of_two() {
        let ps = page_size();
        assert!(ps >= 4096);
        assert!(ps.is_power_of_two());
        assert_eq!(page_size(), ps);
        assert_eq!(page_align_down(ps as u64 + 123), ps as u64);
        assert_eq!(page_align_down(0), 0);
    }

    #[test]
    fn test_available_memory_bytes_is_nonzero() {
        assert!(available_memory_bytes().is_some_and(|v| v > 0));
    }

    #[test]
    fn test_try_alloc_zeroed_vec_oom_fails_cleanly() {
        let err = try_alloc_zeroed_vec(usize::MAX).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(try_alloc_zeroed_vec(16).unwrap().len(), 16);
        let mut reuse = Vec::new();
        try_resize_zeroed_vec(&mut reuse, 32).unwrap();
        assert_eq!(reuse.len(), 32);
        let err_grow = try_resize_zeroed_vec(&mut reuse, usize::MAX).unwrap_err();
        assert_eq!(err_grow.kind(), io::ErrorKind::OutOfMemory);
    }

    #[test]
    fn test_open_regular_file_readonly_rejects_directory() {
        let err = open_regular_file_readonly(&std::env::temp_dir()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn test_advise_mmap_null_and_zero_are_safe_noops() {
        // SAFETY: Null/zero inputs return immediately without invoking `madvise`.
        unsafe {
            advise_mmap_willneed(std::ptr::null(), 0);
            advise_mmap_sequential(std::ptr::null(), 0);
            advise_mmap_normal(std::ptr::null(), 0);
        }
    }

    #[test]
    fn test_read_at_exact_or_eof_does_not_move_cursor() {
        let path = std::env::temp_dir().join("hexing_os_io_pread_test.bin");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(b"0123456789abcdef").unwrap();
        }

        let mut file = open_regular_file_readonly(&path).unwrap();
        file.seek(SeekFrom::Start(3)).unwrap();

        let mut buf = [0u8; 6];
        let n = read_at_exact_or_eof(&file, 8, &mut buf).unwrap();
        assert_eq!(n, 6);
        assert_eq!(&buf, b"89abcd");
        assert_eq!(file.stream_position().unwrap(), 3);

        let mut tail = [0u8; 8];
        let n_tail = read_at_exact_or_eof(&file, 12, &mut tail).unwrap();
        assert_eq!(n_tail, 4);
        assert_eq!(&tail[..4], b"cdef");

        advise_warm_file(&file, 0, 16);
        configure_nocache(&file, true);
        configure_nocache(&file, false);
        configure_sequential(&file, 0, 16);
        drop_file_page_cache(&file, 16);

        let _ = std::fs::remove_file(&path);
    }
}
