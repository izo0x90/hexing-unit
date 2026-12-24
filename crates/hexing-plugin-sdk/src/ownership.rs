//! Panic-safe, zero-UB FFI slice ownership & raw pointer validation helpers.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::abi::{FFISlice, FFIStatus};

/// Transfers ownership of `bytes` across the C-ABI boundary as an `FFISlice`.
///
/// Returns `FFISlice::empty()` (`ptr: null, len: 0`) for empty buffers so the host
/// never invokes `free_slice` on a zero-length dangling `NonNull` pointer.
pub fn into_owned_ffi_slice(bytes: Vec<u8>) -> FFISlice {
    if bytes.is_empty() {
        return FFISlice::empty();
    }
    let boxed: Box<[u8]> = bytes.into_boxed_slice();
    let len = boxed.len() as u64;
    let ptr = Box::into_raw(boxed) as *const u8;
    FFISlice { ptr, len }
}

/// Transfers ownership of a UTF-8 `String` across the C-ABI boundary.
pub fn into_owned_ffi_string(text: String) -> FFISlice {
    into_owned_ffi_slice(text.into_bytes())
}

/// Frees an `FFISlice` previously allocated by [`into_owned_ffi_slice`] inside this plugin.
///
/// Always zeroes `ptr` and `len` before dropping so repeated calls are harmless no-ops,
/// and catches panics so unwinding never crosses the C-ABI boundary.
///
/// # Safety
/// `slice` must be null or point to a valid, mutable `FFISlice` allocated by this crate's
/// allocator via [`into_owned_ffi_slice`].
pub unsafe fn free_owned_ffi_slice(slice: *mut FFISlice) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if slice.is_null() || !slice.is_aligned() {
            return;
        }
        let s = unsafe { &mut *slice };
        let ptr = s.ptr;
        let len_u64 = s.len;
        s.ptr = std::ptr::null();
        s.len = 0;

        if ptr.is_null() || len_u64 == 0 {
            return;
        }
        let Ok(len) = usize::try_from(len_u64) else {
            return;
        };
        if len > isize::MAX as usize {
            return;
        }
        let raw_slice = std::ptr::slice_from_raw_parts_mut(ptr as *mut u8, len);
        let _ = unsafe { Box::from_raw(raw_slice) };
    }));
}

/// Safely validates a `(ptr, len)` FFI pair into a Rust slice without UB on `(null, 0)`.
///
/// # Safety
/// If `len > 0`, `ptr` must be non-null, properly aligned, and valid for `len` elements.
pub unsafe fn ffi_raw_slice<'a, T>(ptr: *const T, len: u64) -> Result<&'a [T], FFIStatus> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() || !ptr.is_aligned() {
        return Err(FFIStatus::INVALID_ARG);
    }
    let count = usize::try_from(len).map_err(|_| FFIStatus::INVALID_ARG)?;
    let elem_size = std::mem::size_of::<T>().max(1);
    let max_count = (isize::MAX as usize) / elem_size;
    if count > max_count {
        return Err(FFIStatus::INVALID_ARG);
    }
    // SAFETY: Validated non-null, aligned, and `count * size_of::<T>() <= isize::MAX`.
    Ok(unsafe { std::slice::from_raw_parts(ptr, count) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_owned_ffi_slice_empty_roundtrip_and_double_free_safety() {
        let mut empty = into_owned_ffi_slice(Vec::new());
        assert!(empty.ptr.is_null());
        assert_eq!(empty.len, 0);
        unsafe { free_owned_ffi_slice(&mut empty) };
        unsafe { free_owned_ffi_slice(std::ptr::null_mut()) };

        let mut owned = into_owned_ffi_string("hello-sdk".to_string());
        assert!(!owned.ptr.is_null());
        assert_eq!(owned.len, 9);
        let view = unsafe { owned.as_str() }.unwrap();
        assert_eq!(view, "hello-sdk");

        unsafe { free_owned_ffi_slice(&mut owned) };
        assert!(owned.ptr.is_null());
        assert_eq!(owned.len, 0);
        // Second free is a safe no-op
        unsafe { free_owned_ffi_slice(&mut owned) };
    }

    #[test]
    fn test_ffi_raw_slice_handles_null_empty_and_rejects_null_nonempty() {
        let empty = unsafe { ffi_raw_slice::<u8>(std::ptr::null(), 0) }.unwrap();
        assert!(empty.is_empty());

        let err = unsafe { ffi_raw_slice::<u8>(std::ptr::null(), 4) }.unwrap_err();
        assert_eq!(err, FFIStatus::INVALID_ARG);

        let data = [1u8, 2, 3];
        let slice = unsafe { ffi_raw_slice(data.as_ptr(), data.len() as u64) }.unwrap();
        assert_eq!(slice, &[1, 2, 3]);
    }
}
