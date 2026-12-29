//! Safe, stack-scoped random-access reader wrapper around C-ABI v3 [`FFIByteSource`].

use std::fmt;
use std::marker::PhantomData;

use crate::abi::{BYTE_SOURCE_FLAG_EXPLICIT_RANGE, FFIByteSource, FFIStatus};

const MAX_READ_LOOP_ITERS: usize = 4096;

/// Error returned by [`ByteSource`] positional reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteSourceError {
    Unavailable,
    BudgetExceeded,
    UnexpectedEof,
    InvalidArg,
    IoError,
    CapacityExceeded,
    OutOfMemory,
    OffsetOverflow,
}

impl fmt::Display for ByteSourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(f, "host byte source unavailable"),
            Self::BudgetExceeded => write!(f, "host byte source read budget exceeded"),
            Self::UnexpectedEof => write!(f, "unexpected EOF while reading byte source"),
            Self::InvalidArg => write!(f, "invalid byte source read argument"),
            Self::IoError => write!(f, "host byte source I/O or truncation error"),
            Self::CapacityExceeded => write!(f, "requested byte source read exceeds safety cap"),
            Self::OutOfMemory => write!(f, "out of memory allocating byte source buffer"),
            Self::OffsetOverflow => write!(f, "byte source offset arithmetic overflow"),
        }
    }
}

impl std::error::Error for ByteSourceError {}

#[derive(Copy, Clone)]
enum ByteSourceInner<'a> {
    None,
    Ffi(FFIByteSource),
    Slice { data: &'a [u8], explicit_range: bool },
}

/// Safe, lifetime-bound random-access reader backed by the host's `FileBacking`
/// (`HeapSnapshot` / `Mmap` / `PagedPread` / `derived://`).
///
/// Intentionally `!Send` and `!Sync` and bound to the enclosing FFI call lifetime `'a`.
#[derive(Copy, Clone)]
pub struct ByteSource<'a> {
    inner: ByteSourceInner<'a>,
    _marker: PhantomData<&'a ()>,
}

impl<'a> ByteSource<'a> {
    /// Returns an empty/unavailable [`ByteSource`].
    pub const fn empty() -> Self {
        Self {
            inner: ByteSourceInner::None,
            _marker: PhantomData,
        }
    }

    /// Safe in-memory [`ByteSource`] over a slice (ideal for `#![deny(unsafe_code)]` tests).
    pub const fn from_slice(data: &'a [u8]) -> Self {
        Self {
            inner: ByteSourceInner::Slice {
                data,
                explicit_range: false,
            },
            _marker: PhantomData,
        }
    }

    /// Safe in-memory [`ByteSource`] flagged with `explicit_range = true` for unit tests.
    pub const fn from_slice_explicit(data: &'a [u8]) -> Self {
        Self {
            inner: ByteSourceInner::Slice {
                data,
                explicit_range: true,
            },
            _marker: PhantomData,
        }
    }

    /// Validates a nullable `*const FFIByteSource` passed across C-ABI into a scoped `ByteSource`.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, aligned `FFIByteSource` whose `ctx` and
    /// `read_at` remain valid for lifetime `'a`.
    pub unsafe fn from_raw_ptr(ptr: *const FFIByteSource) -> Result<Self, FFIStatus> {
        if ptr.is_null() {
            return Ok(Self::empty());
        }
        if !ptr.is_aligned() {
            return Err(FFIStatus::INVALID_ARG);
        }
        let raw = unsafe { *ptr };
        if !raw.is_available() {
            return Ok(Self::empty());
        }
        Ok(Self {
            inner: ByteSourceInner::Ffi(raw),
            _marker: PhantomData,
        })
    }

    #[inline]
    pub const fn is_available(&self) -> bool {
        match self.inner {
            ByteSourceInner::None => false,
            ByteSourceInner::Ffi(raw) => raw.is_available(),
            ByteSourceInner::Slice { .. } => true,
        }
    }

    #[inline]
    pub const fn total_len(&self) -> u64 {
        match self.inner {
            ByteSourceInner::None => 0,
            ByteSourceInner::Ffi(raw) => raw.total_len,
            ByteSourceInner::Slice { data, .. } => data.len() as u64,
        }
    }

    #[inline]
    pub const fn is_explicit_range(&self) -> bool {
        match self.inner {
            ByteSourceInner::None => false,
            ByteSourceInner::Ffi(raw) => (raw.flags & BYTE_SOURCE_FLAG_EXPLICIT_RANGE) != 0,
            ByteSourceInner::Slice { explicit_range, .. } => explicit_range,
        }
    }

    /// Performs a single bounded positional read at `file_offset`.
    /// Returns `Ok(0)` at EOF or when `dst` is empty.
    pub fn read_at(&self, file_offset: u64, dst: &mut [u8]) -> Result<usize, ByteSourceError> {
        if dst.is_empty() {
            return Ok(0);
        }
        match self.inner {
            ByteSourceInner::None => Err(ByteSourceError::Unavailable),
            ByteSourceInner::Slice { data, .. } => {
                let Ok(off) = usize::try_from(file_offset) else {
                    return Ok(0);
                };
                if off >= data.len() {
                    return Ok(0);
                }
                let n = (data.len() - off).min(dst.len());
                dst[..n].copy_from_slice(&data[off..off + n]);
                Ok(n)
            }
            ByteSourceInner::Ffi(raw) => {
                let Some(read_fn) = raw.read_at else {
                    return Err(ByteSourceError::Unavailable);
                };
                if raw.ctx.is_null() {
                    return Err(ByteSourceError::Unavailable);
                }
                if file_offset >= raw.total_len {
                    return Ok(0);
                }
                let mut out_read: u64 = 0;
                let status = unsafe {
                    read_fn(
                        raw.ctx,
                        file_offset,
                        dst.as_mut_ptr(),
                        dst.len() as u64,
                        &mut out_read,
                    )
                };
                match status {
                    FFIStatus::OK => {
                        let n = usize::try_from(out_read).map_err(|_| ByteSourceError::IoError)?;
                        if n > dst.len() {
                            return Err(ByteSourceError::IoError);
                        }
                        Ok(n)
                    }
                    FFIStatus::BUDGET_EXCEEDED => Err(ByteSourceError::BudgetExceeded),
                    FFIStatus::INVALID_ARG => Err(ByteSourceError::InvalidArg),
                    _ => Err(ByteSourceError::IoError),
                }
            }
        }
    }

    /// Reads exactly `dst.len()` bytes starting at `file_offset`, looping across host
    /// `max_single_read` chunks and returning [`ByteSourceError::UnexpectedEof`] on short read.
    pub fn read_exact_at(&self, file_offset: u64, dst: &mut [u8]) -> Result<(), ByteSourceError> {
        let mut filled = 0usize;
        let mut iters = 0usize;
        while filled < dst.len() {
            if iters >= MAX_READ_LOOP_ITERS {
                return Err(ByteSourceError::BudgetExceeded);
            }
            iters += 1;
            let pos = file_offset
                .checked_add(filled as u64)
                .ok_or(ByteSourceError::OffsetOverflow)?;
            let n = self.read_at(pos, &mut dst[filled..])?;
            if n == 0 {
                return Err(ByteSourceError::UnexpectedEof);
            }
            filled += n;
        }
        Ok(())
    }

    /// Reads up to `len` bytes at `file_offset` (strictly capped by `cap`), looping across
    /// partial reads and truncating cleanly at EOF.
    pub fn read_vec_at(
        &self,
        file_offset: u64,
        len: usize,
        cap: usize,
    ) -> Result<Vec<u8>, ByteSourceError> {
        if len > cap {
            return Err(ByteSourceError::CapacityExceeded);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        if !self.is_available() {
            return Err(ByteSourceError::Unavailable);
        }
        let total = self.total_len();
        if file_offset >= total {
            return Ok(Vec::new());
        }
        let avail = (total - file_offset).min(len as u64) as usize;
        let mut buf = Vec::new();
        buf.try_reserve_exact(avail)
            .map_err(|_| ByteSourceError::OutOfMemory)?;
        buf.resize(avail, 0);

        let mut filled = 0usize;
        let mut iters = 0usize;
        while filled < avail {
            if iters >= MAX_READ_LOOP_ITERS {
                return Err(ByteSourceError::BudgetExceeded);
            }
            iters += 1;
            let pos = file_offset
                .checked_add(filled as u64)
                .ok_or(ByteSourceError::OffsetOverflow)?;
            let n = self.read_at(pos, &mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

impl fmt::Debug for ByteSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByteSource")
            .field("available", &self.is_available())
            .field("total_len", &self.total_len())
            .field("explicit_range", &self.is_explicit_range())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_byte_source_slice_read_exact_and_vec() {
        let data = b"0123456789ABCDEF";
        let src = ByteSource::from_slice(data);
        assert!(src.is_available());
        assert_eq!(src.total_len(), 16);
        assert!(!src.is_explicit_range());

        let mut buf = [0u8; 4];
        src.read_exact_at(10, &mut buf).unwrap();
        assert_eq!(&buf, b"ABCD");

        assert_eq!(
            src.read_exact_at(14, &mut buf),
            Err(ByteSourceError::UnexpectedEof)
        );

        let v = src.read_vec_at(12, 10, 16).unwrap();
        assert_eq!(&v, b"CDEF");
        assert_eq!(
            src.read_vec_at(0, 32, 16),
            Err(ByteSourceError::CapacityExceeded)
        );
    }

    #[test]
    fn test_byte_source_ffi_chunked_loop_and_budget() {
        unsafe extern "C" fn chunked_read(
            ctx: *const std::ffi::c_void,
            file_offset: u64,
            out_ptr: *mut u8,
            out_len: u64,
            out_read: *mut u64,
        ) -> FFIStatus {
            let slice = unsafe { &*(ctx as *const &[u8]) };
            let off = file_offset as usize;
            if off >= slice.len() {
                unsafe { *out_read = 0 };
                return FFIStatus::OK;
            }
            // Deliberately clamp to 3 bytes per call to verify looping in read_vec_at/read_exact_at.
            let n = (slice.len() - off).min(out_len as usize).min(3);
            unsafe {
                std::ptr::copy_nonoverlapping(slice.as_ptr().add(off), out_ptr, n);
                *out_read = n as u64;
            }
            FFIStatus::OK
        }

        let payload: &[u8] = b"HELLO_WORLD_1234";
        let raw = FFIByteSource {
            ctx: (&payload as *const &[u8]).cast(),
            total_len: payload.len() as u64,
            read_at: Some(chunked_read),
            flags: BYTE_SOURCE_FLAG_EXPLICIT_RANGE,
        };
        let src = unsafe { ByteSource::from_raw_ptr(&raw) }.unwrap();
        assert!(src.is_available());
        assert!(src.is_explicit_range());
        let got = src.read_vec_at(2, 10, 64).unwrap();
        assert_eq!(&got, b"LLO_WORLD_");
        let mut exact = [0u8; 7];
        src.read_exact_at(6, &mut exact).unwrap();
        assert_eq!(&exact, b"WORLD_1");
    }
}
