//! Stack-scoped, SIGBUS-safe, budget-enforced host implementation of C-ABI v3 [`FFIByteSource`].
//!
//! Bridges dynamic C-ABI plugins directly onto [`BackingReadHandle`] (`HeapSnapshot`, `Mmap`,
//! `PagedPread`, and `derived://` buffers) without copying large contiguous slices across FFI.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::abi::{BYTE_SOURCE_FLAG_EXPLICIT_RANGE, FFIByteSource, FFIStatus};
use crate::backing::BackingReadHandle;

/// Maximum bytes transferred in a single `read_at` call during interactive viewport `transform`.
pub const VIEWPORT_MAX_SINGLE_READ: usize = 256 * 1024;
/// Maximum cumulative bytes read across all `read_at` calls in one viewport `transform`.
pub const VIEWPORT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum `read_at` callback invocations in one viewport `transform`.
pub const VIEWPORT_MAX_CALLS: u64 = 128;

/// Maximum bytes transferred in a single `read_at` call during MCP / CLI `invoke_tool`.
pub const TOOL_MAX_SINGLE_READ: usize = 4 * 1024 * 1024;
/// Maximum cumulative bytes read across all `read_at` calls in one `invoke_tool`.
pub const TOOL_MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum `read_at` callback invocations in one `invoke_tool`.
pub const TOOL_MAX_CALLS: u64 = 4096;

/// Budget profile governing plugin `FFIByteSource::read_at` usage for a single FFI call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteSourceBudget {
    pub max_single_read: usize,
    pub max_total_bytes: u64,
    pub max_calls: u64,
}

impl ByteSourceBudget {
    pub const VIEWPORT: Self = Self {
        max_single_read: VIEWPORT_MAX_SINGLE_READ,
        max_total_bytes: VIEWPORT_MAX_TOTAL_BYTES,
        max_calls: VIEWPORT_MAX_CALLS,
    };

    pub const TOOL: Self = Self {
        max_single_read: TOOL_MAX_SINGLE_READ,
        max_total_bytes: TOOL_MAX_TOTAL_BYTES,
        max_calls: TOOL_MAX_CALLS,
    };
}

/// Stack-allocated host context passed opaquely through [`FFIByteSource::ctx`].
///
/// Valid strictly for the lifetime of the enclosing FFI call; never heap-allocates.
pub struct HostByteSourceCtx<'a> {
    handle: &'a BackingReadHandle,
    total_len: u64,
    budget: ByteSourceBudget,
    bytes_read: AtomicU64,
    call_count: AtomicU64,
    flags: u64,
}

impl<'a> HostByteSourceCtx<'a> {
    pub fn new(handle: &'a BackingReadHandle, budget: ByteSourceBudget, flags: u64) -> Self {
        Self {
            handle,
            total_len: handle.file_size(),
            budget,
            bytes_read: AtomicU64::new(0),
            call_count: AtomicU64::new(0),
            flags,
        }
    }

    pub fn for_viewport(handle: &'a BackingReadHandle) -> Self {
        Self::new(handle, ByteSourceBudget::VIEWPORT, 0)
    }

    pub fn for_tool(handle: &'a BackingReadHandle, explicit_range: bool) -> Self {
        let flags = if explicit_range {
            BYTE_SOURCE_FLAG_EXPLICIT_RANGE
        } else {
            0
        };
        Self::new(handle, ByteSourceBudget::TOOL, flags)
    }

    /// Builds an [`FFIByteSource`] pointing to `self`.
    ///
    /// Callers MUST keep `self` pinned in place on the stack for the entire duration of the
    /// FFI call receiving this descriptor.
    pub fn as_ffi(&self) -> FFIByteSource {
        FFIByteSource {
            ctx: (self as *const Self).cast::<c_void>(),
            total_len: self.total_len,
            read_at: Some(host_read_at),
            flags: self.flags,
        }
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Acquire)
    }

    pub fn call_count(&self) -> u64 {
        self.call_count.load(Ordering::Acquire)
    }
}

fn ranges_overlap(a_start: usize, a_len: usize, b_start: usize, b_len: usize) -> bool {
    let Some(a_end) = a_start.checked_add(a_len) else {
        return true;
    };
    let Some(b_end) = b_start.checked_add(b_len) else {
        return true;
    };
    a_start < b_end && b_start < a_end
}

fn pointer_overlaps_backing(ptr: usize, len: usize, host: &HostByteSourceCtx<'_>) -> bool {
    if let Some(slice) = host.handle.borrow_direct_slice() {
        return ranges_overlap(ptr, len, slice.as_ptr() as usize, slice.len());
    }
    false
}

fn validate_out_read_disjoint(out_read: *mut u64, ctx: *const c_void) -> bool {
    let read_start = out_read as usize;
    let read_len = std::mem::size_of::<u64>();
    if read_start.checked_add(read_len).is_none() {
        return false;
    }
    let ctx_start = ctx as usize;
    let ctx_len = std::mem::size_of::<HostByteSourceCtx<'_>>();
    !ranges_overlap(read_start, read_len, ctx_start, ctx_len)
}

fn validate_out_buffer_disjoint(
    out_ptr: *mut u8,
    req_len: usize,
    out_read: *mut u64,
    ctx: *const c_void,
    host: &HostByteSourceCtx<'_>,
) -> bool {
    let out_start = out_ptr as usize;
    if out_start.checked_add(req_len).is_none() {
        return false;
    }
    let read_start = out_read as usize;
    let read_len = std::mem::size_of::<u64>();
    if ranges_overlap(out_start, req_len, read_start, read_len) {
        return false;
    }
    let ctx_start = ctx as usize;
    let ctx_len = std::mem::size_of::<HostByteSourceCtx<'_>>();
    if ranges_overlap(out_start, req_len, ctx_start, ctx_len) {
        return false;
    }
    !pointer_overlaps_backing(out_start, req_len, host)
}

fn reserve_call_slot(host: &HostByteSourceCtx<'_>) -> bool {
    host.call_count
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            if count < host.budget.max_calls {
                count.checked_add(1)
            } else {
                None
            }
        })
        .is_ok()
}

fn reserve_byte_budget(host: &HostByteSourceCtx<'_>, max_possible: u64) -> Option<u64> {
    let mut reserved = 0u64;
    let ok = host
        .bytes_read
        .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            let rem = host.budget.max_total_bytes.saturating_sub(used);
            if rem == 0 {
                return None;
            }
            let take = max_possible.min(rem);
            reserved = take;
            used.checked_add(take)
        })
        .is_ok();
    ok.then_some(reserved)
}

unsafe fn host_read_at_inner(
    ctx: *const c_void,
    file_offset: u64,
    out_ptr: *mut u8,
    out_len: u64,
    out_read: *mut u64,
) -> FFIStatus {
    let host_ptr = ctx.cast::<HostByteSourceCtx<'_>>();
    if out_read.is_null() || !out_read.is_aligned() || host_ptr.is_null() || !host_ptr.is_aligned() {
        return FFIStatus::INVALID_ARG;
    }
    if !validate_out_read_disjoint(out_read, ctx) {
        return FFIStatus::INVALID_ARG;
    }
    // SAFETY: Caller passes a valid stack-scoped `HostByteSourceCtx` pointer disjoint from `out_read`.
    let host = unsafe { &*host_ptr };
    if pointer_overlaps_backing(out_read as usize, std::mem::size_of::<u64>(), host) {
        return FFIStatus::INVALID_ARG;
    }
    // SAFETY: Verified non-null, aligned, and disjoint from `ctx` and host backing memory.
    unsafe { *out_read = 0 };

    if !reserve_call_slot(host) {
        return FFIStatus::BUDGET_EXCEEDED;
    }
    if out_len == 0 {
        return FFIStatus::OK;
    }
    if out_ptr.is_null() || out_len > isize::MAX as u64 {
        return FFIStatus::INVALID_ARG;
    }
    if file_offset >= host.total_len {
        return FFIStatus::OK;
    }

    let max_possible = out_len
        .min(host.budget.max_single_read as u64)
        .min(host.total_len.saturating_sub(file_offset));
    if max_possible == 0 {
        return FFIStatus::BUDGET_EXCEEDED;
    }
    let Some(reserved) = reserve_byte_budget(host, max_possible) else {
        return FFIStatus::BUDGET_EXCEEDED;
    };
    let req_len = reserved as usize;

    if !validate_out_buffer_disjoint(out_ptr, req_len, out_read, ctx, host) {
        host.bytes_read.fetch_sub(reserved, Ordering::Release);
        return FFIStatus::INVALID_ARG;
    }

    // SAFETY: `out_ptr` is non-null, `req_len <= isize::MAX`, no wraparound, and disjoint
    // from `out_read` and `ctx`; slice lifetime ends before writing `*out_read`.
    let read_result = {
        let dst = unsafe { std::slice::from_raw_parts_mut(out_ptr, req_len) };
        host.handle.read_at_guarded(file_offset, dst)
    };

    match read_result {
        Ok(actual) => {
            let refund = reserved.saturating_sub(actual as u64);
            if refund > 0 {
                host.bytes_read.fetch_sub(refund, Ordering::Release);
            }
            // SAFETY: `dst` has been dropped; `out_read` is valid, aligned, and disjoint.
            unsafe { *out_read = actual as u64 };
            FFIStatus::OK
        }
        Err(_) => {
            host.bytes_read.fetch_sub(reserved, Ordering::Release);
            FFIStatus::ERROR
        }
    }
}

/// C-ABI v3 positional read trampoline exported via [`FFIByteSource::read_at`].
/// C-ABI v3 `read_at` callback invoked by dynamic plugins to pull bounded random-access slices.
///
/// # Safety
///
/// - `ctx` must be null or point to a live, properly aligned [`HostByteSourceCtx`] valid for the
///   duration of this call.
/// - `out_read` must be null or point to a valid, properly aligned, writable `u64`.
/// - When `out_len > 0`, `out_ptr` must point to a writable byte buffer of at least `out_len`
///   bytes that does not overlap `out_read` or `ctx`.
pub unsafe extern "C" fn host_read_at(
    ctx: *const c_void,
    file_offset: u64,
    out_ptr: *mut u8,
    out_len: u64,
    out_read: *mut u64,
) -> FFIStatus {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        host_read_at_inner(ctx, file_offset, out_ptr, out_len, out_read)
    }))
    .unwrap_or(FFIStatus::PANIC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_host_byte_source_read_and_budgets() {
        let data = Arc::new((0u8..=255).cycle().take(4096).collect::<Vec<u8>>());
        let handle = BackingReadHandle::from_shared_bytes(data.clone());
        let budget = ByteSourceBudget {
            max_single_read: 64,
            max_total_bytes: 100,
            max_calls: 3,
        };
        let host = HostByteSourceCtx::new(&handle, budget, BYTE_SOURCE_FLAG_EXPLICIT_RANGE);
        let ffi = host.as_ffi();
        assert_eq!(ffi.total_len, 4096);
        assert_eq!(ffi.flags, BYTE_SOURCE_FLAG_EXPLICIT_RANGE);

        let mut buf = [0u8; 128];
        let mut out_read = 999u64;
        // Call 1: capped to max_single_read = 64
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 100, buf.as_mut_ptr(), 128, &mut out_read)
        };
        assert_eq!(st, FFIStatus::OK);
        assert_eq!(out_read, 64);
        assert_eq!(&buf[..64], &data[100..164]);
        assert_eq!(host.bytes_read(), 64);
        assert_eq!(host.call_count(), 1);

        // Call 2: capped to remaining budget = 36
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 200, buf.as_mut_ptr(), 128, &mut out_read)
        };
        assert_eq!(st, FFIStatus::OK);
        assert_eq!(out_read, 36);
        assert_eq!(&buf[..36], &data[200..236]);
        assert_eq!(host.bytes_read(), 100);

        // Call 3: byte budget exhausted
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 300, buf.as_mut_ptr(), 16, &mut out_read)
        };
        assert_eq!(st, FFIStatus::BUDGET_EXCEEDED);
        assert_eq!(out_read, 0);

        // Call 4: call budget exhausted even on 0-byte read
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 0, std::ptr::null_mut(), 0, &mut out_read)
        };
        assert_eq!(st, FFIStatus::BUDGET_EXCEEDED);
    }

    #[test]
    fn test_host_byte_source_rejects_aliased_out_read_and_ctx() {
        let data = Arc::new(vec![0xAAu8; 64]);
        let handle = BackingReadHandle::from_shared_bytes(data);
        let host = HostByteSourceCtx::for_viewport(&handle);
        let ffi = host.as_ffi();

        let mut out_read = 0u64;
        let overlap_ptr = (&mut out_read as *mut u64).cast::<u8>();
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 0, overlap_ptr, 8, &mut out_read)
        };
        assert_eq!(st, FFIStatus::INVALID_ARG);
        assert_eq!(host.bytes_read(), 0);

        let ctx_overlap = ffi.ctx.cast_mut().cast::<u8>();
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 0, ctx_overlap, 8, &mut out_read)
        };
        assert_eq!(st, FFIStatus::INVALID_ARG);
        assert_eq!(host.bytes_read(), 0);

        // C1: out_read aliasing ctx must be rejected BEFORE zeroing ctx
        let aliased_out_read = ffi.ctx.cast_mut().cast::<u64>();
        let mut safe_buf = [0u8; 8];
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 0, safe_buf.as_mut_ptr(), 8, aliased_out_read)
        };
        assert_eq!(st, FFIStatus::INVALID_ARG);
        assert_eq!(host.bytes_read(), 0);

        // C2: out_ptr or out_read aliasing HeapSnapshot backing must be rejected
        let backing_ptr = handle.borrow_direct_slice().unwrap().as_ptr().cast_mut();
        let st = unsafe {
            (ffi.read_at.unwrap())(ffi.ctx, 0, backing_ptr, 8, &mut out_read)
        };
        assert_eq!(st, FFIStatus::INVALID_ARG);
        assert_eq!(host.bytes_read(), 0);
    }

    #[test]
    fn test_zero_max_single_read_returns_budget_exceeded_and_stale_v2_rejected() {
        let data = Arc::new(vec![0x55u8; 64]);
        let handle = BackingReadHandle::from_shared_bytes(data);
        let budget = ByteSourceBudget {
            max_single_read: 0,
            max_total_bytes: 64,
            max_calls: 4,
        };
        let host = HostByteSourceCtx::new(&handle, budget, 0);
        let ffi = host.as_ffi();
        let mut buf = [0u8; 8];
        let mut out_read = 99u64;
        let st = unsafe { (ffi.read_at.unwrap())(ffi.ctx, 0, buf.as_mut_ptr(), 8, &mut out_read) };
        assert_eq!(st, FFIStatus::BUDGET_EXCEEDED);
        assert_eq!(out_read, 0);

        #[repr(C, align(8))]
        struct StaleV2Prefix {
            abi_version: u32,
            _pad: u32,
        }
        let stale_v2 = StaleV2Prefix { abi_version: 2, _pad: 0 };
        let stale_ptr = (&stale_v2 as *const StaleV2Prefix).cast::<crate::abi::FFIPluginVTable>();
        match unsafe { crate::plugin_tools::validate_and_read_vtable(stale_ptr) } {
            Err(err) => assert!(err.to_string().contains("ABI version mismatch")),
            Ok(_) => panic!("stale v2 vtable must be rejected"),
        }
    }
}
