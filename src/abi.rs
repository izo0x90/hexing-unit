//! C-ABI FFI boundary types, VTable definitions, and memory ownership structures for dynamic .dylib plugins.

pub const HEXING_ABI_VERSION: u32 = 2;

#[repr(transparent)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FFIStatus(pub u32);

#[allow(non_upper_case_globals)]
impl FFIStatus {
    pub const OK: Self = Self(0);
    pub const PANIC: Self = Self(1);
    pub const ERROR: Self = Self(2);
    pub const INVALID_ARG: Self = Self(3);

    pub const Ok: Self = Self::OK;
    pub const Panic: Self = Self::PANIC;
    pub const Error: Self = Self::ERROR;
    pub const InvalidArg: Self = Self::INVALID_ARG;
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct FFISlice {
    pub ptr: *const u8,
    pub len: u64,
}

unsafe impl Send for FFISlice {}
unsafe impl Sync for FFISlice {}

impl FFISlice {
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null(),
            len: 0,
        }
    }

    /// Convert `FFISlice` into a Rust byte slice if `ptr` is valid or empty.
    ///
    /// # Safety
    ///
    /// `ptr` must be valid for reads up to `len` bytes or null if `len == 0`.
    pub unsafe fn as_byte_slice<'a>(&self) -> Option<&'a [u8]> {
        if self.ptr.is_null() {
            if self.len == 0 {
                Some(&[])
            } else {
                None
            }
        } else {
            // SAFETY: Caller guarantees self.ptr is valid for self.len bytes.
            Some(unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) })
        }
    }

    /// Convert `FFISlice` into a Rust `&str` slice.
    ///
    /// # Safety
    ///
    /// `ptr` must be valid for reads up to `len` bytes or null if `len == 0`.
    #[allow(invalid_from_utf8)]
    pub unsafe fn as_str<'a>(&self) -> Result<&'a str, std::str::Utf8Error> {
        // SAFETY: Caller guarantees self.ptr is valid for self.len bytes.
        let bytes = unsafe { self.as_byte_slice() }
            .ok_or_else(|| std::str::from_utf8(&[0xFF]).unwrap_err())?;
        std::str::from_utf8(bytes)
    }
}

pub const MATCH_RANGE_PADDING_LEN: usize = 7;
pub const PANE_METADATA_PADDING_LEN: usize = 6;

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FFIMatchRange {
    pub start: u64,
    pub end: u64,
    pub is_active: u8,
    pub _padding: [u8; MATCH_RANGE_PADDING_LEN],
}

#[repr(transparent)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FFIPaneWidthKind(pub u8);

#[allow(non_upper_case_globals)]
impl FFIPaneWidthKind {
    pub const FIXED: Self = Self(0);
    pub const PROPORTIONAL: Self = Self(1);

    pub const Fixed: Self = Self::FIXED;
    pub const Proportional: Self = Self::PROPORTIONAL;
}

/// RAII scope guard wrapping an `FFISlice` and a reference to `FFIPluginVTable`
/// to guarantee `free_slice` is called on drop across all exit paths.
pub struct FFISliceGuard<'a> {
    pub slice: FFISlice,
    vtable: &'a FFIPluginVTable,
}

impl<'a> FFISliceGuard<'a> {
    pub fn new(slice: FFISlice, vtable: &'a FFIPluginVTable) -> Self {
        Self { slice, vtable }
    }
}

impl Drop for FFISliceGuard<'_> {
    fn drop(&mut self) {
        if !self.slice.ptr.is_null() {
            unsafe { (self.vtable.free_slice)(&mut self.slice) };
        }
    }
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct FFIPaneMetadata {
    pub id: FFISlice,
    pub header: FFISlice,
    pub width_value: u64,
    pub width_kind: FFIPaneWidthKind,
    pub kind: u8, // 0=Header, 1=Content
    pub _padding: [u8; PANE_METADATA_PADDING_LEN],
}

unsafe impl Send for FFIPaneMetadata {}
unsafe impl Sync for FFIPaneMetadata {}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct FFIPluginManifest {
    pub plugin_id: FFISlice,
    pub plugin_name: FFISlice,
    pub plugin_description: FFISlice,
    pub panes_ptr: *const FFIPaneMetadata,
    pub panes_len: u64,
    pub mcp_tool_json_schema: FFISlice,
}

unsafe impl Send for FFIPluginManifest {}
unsafe impl Sync for FFIPluginManifest {}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct FFIPluginVTable {
    pub abi_version: u32,
    pub _padding0: u32,
    pub manifest: unsafe extern "C" fn(out: *mut FFIPluginManifest) -> FFIStatus,
    pub create: unsafe extern "C" fn(out_inst: *mut *mut std::ffi::c_void) -> FFIStatus,
    pub calculate_cols: unsafe extern "C" fn(inst: *const std::ffi::c_void, total_width: u64, out_cols: *mut u64) -> FFIStatus,
    pub align_to_row_start: unsafe extern "C" fn(inst: *const std::ffi::c_void, offset: u64, cols: u64, out_offset: *mut u64) -> FFIStatus,
    pub offset_to_local_coords: unsafe extern "C" fn(
        inst: *const std::ffi::c_void,
        offset: u64,
        view_start: u64,
        cols: u64,
        out_row: *mut u64,
        out_col: *mut u64,
    ) -> FFIStatus,
    pub transform: unsafe extern "C" fn(
        inst: *mut std::ffi::c_void,
        bytes_ptr: *const u8,
        len: u64,
        cols: u64,
        start_offset: u64,
        cursor_offset: u64,
        matches_ptr: *const FFIMatchRange,
        matches_len: u64,
        active_match_idx: i64,
    ) -> FFIStatus,
    pub line_count: unsafe extern "C" fn(inst: *const std::ffi::c_void, out_count: *mut u64) -> FFIStatus,
    pub get_pane_line: unsafe extern "C" fn(
        inst: *const std::ffi::c_void,
        pane_idx: u64,
        line_idx: u64,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub get_agent_representation: unsafe extern "C" fn(
        inst: *const std::ffi::c_void,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub invoke_tool: unsafe extern "C" fn(
        inst: *mut std::ffi::c_void,
        bytes_ptr: *const u8,
        bytes_len: u64,
        offset: u64,
        tool_name: FFISlice,
        args_json: FFISlice,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub free_slice: unsafe extern "C" fn(slice: *mut FFISlice),
    pub destroy: unsafe extern "C" fn(inst: *mut std::ffi::c_void) -> FFIStatus,
}

unsafe impl Send for FFIPluginVTable {}
unsafe impl Sync for FFIPluginVTable {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ffi_status_layout() {
        assert_eq!(std::mem::size_of::<FFIStatus>(), 4);
        assert_eq!(std::mem::align_of::<FFIStatus>(), 4);
    }

    #[test]
    fn test_ffi_status_constants() {
        assert_eq!(FFIStatus::OK.0, 0);
        assert_eq!(FFIStatus::PANIC.0, 1);
        assert_eq!(FFIStatus::ERROR.0, 2);
        assert_eq!(FFIStatus::INVALID_ARG.0, 3);

        assert_eq!(FFIStatus::Ok.0, 0);
        assert_eq!(FFIStatus::Panic.0, 1);
        assert_eq!(FFIStatus::Error.0, 2);
        assert_eq!(FFIStatus::InvalidArg.0, 3);
    }

    #[test]
    fn test_ffi_pane_width_kind_layout() {
        assert_eq!(std::mem::size_of::<FFIPaneWidthKind>(), 1);
        assert_eq!(std::mem::align_of::<FFIPaneWidthKind>(), 1);
    }

    #[test]
    fn test_ffi_pane_width_kind_constants() {
        assert_eq!(FFIPaneWidthKind::FIXED.0, 0);
        assert_eq!(FFIPaneWidthKind::PROPORTIONAL.0, 1);

        assert_eq!(FFIPaneWidthKind::Fixed.0, 0);
        assert_eq!(FFIPaneWidthKind::Proportional.0, 1);
    }

    fn make_dummy_vtable() -> FFIPluginVTable {
        unsafe extern "C" fn dummy_manifest(_: *mut FFIPluginManifest) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_create(_: *mut *mut std::ffi::c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_destroy(_: *mut std::ffi::c_void) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_calculate_cols(_: *const std::ffi::c_void, t: u64, out: *mut u64) -> FFIStatus { unsafe { *out = t; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_align_to_row_start(_: *const std::ffi::c_void, o: u64, _: u64, out: *mut u64) -> FFIStatus { unsafe { *out = o; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_offset_to_local_coords(_: *const std::ffi::c_void, _: u64, _: u64, _: u64, r: *mut u64, c: *mut u64) -> FFIStatus { unsafe { *r = 0; *c = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_transform(_: *mut std::ffi::c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_line_count(_: *const std::ffi::c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_get_pane_line(_: *const std::ffi::c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_get_agent_representation(_: *const std::ffi::c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_invoke_tool(_: *mut std::ffi::c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_free_slice(_: *mut FFISlice) {}

        FFIPluginVTable {
            abi_version: HEXING_ABI_VERSION,
            _padding0: 0,
            manifest: dummy_manifest,
            create: dummy_create,
            destroy: dummy_destroy,
            calculate_cols: dummy_calculate_cols,
            align_to_row_start: dummy_align_to_row_start,
            offset_to_local_coords: dummy_offset_to_local_coords,
            transform: dummy_transform,
            line_count: dummy_line_count,
            get_pane_line: dummy_get_pane_line,
            get_agent_representation: dummy_get_agent_representation,
            invoke_tool: dummy_invoke_tool,
            free_slice: dummy_free_slice,
        }
    }

    #[test]
    fn test_ffi_slice_guard_null_ptr() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static FREED: AtomicBool = AtomicBool::new(false);
        FREED.store(false, Ordering::Relaxed);

        unsafe extern "C" fn mock_free(_slice: *mut FFISlice) {
            FREED.store(true, Ordering::Relaxed);
        }

        let mut vtable = make_dummy_vtable();
        vtable.free_slice = mock_free;

        {
            let _guard = FFISliceGuard::new(FFISlice::empty(), &vtable);
        }

        assert!(!FREED.load(Ordering::Relaxed));
    }

    #[test]
    fn test_ffi_slice_guard_raii_cleanup() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static FREED: AtomicBool = AtomicBool::new(false);
        FREED.store(false, Ordering::Relaxed);

        unsafe extern "C" fn mock_free(_slice: *mut FFISlice) {
            FREED.store(true, Ordering::Relaxed);
        }

        let mut vtable = make_dummy_vtable();
        vtable.free_slice = mock_free;

        let dummy_byte: u8 = 42;
        {
            let slice = FFISlice {
                ptr: &dummy_byte as *const u8,
                len: 1,
            };
            let _guard = FFISliceGuard::new(slice, &vtable);
        }

        assert!(FREED.load(Ordering::Relaxed));
    }

    #[test]
    fn test_ffi_slice_null_and_empty() {
        let empty = FFISlice::empty();
        assert!(empty.ptr.is_null());
        assert_eq!(empty.len, 0);

        unsafe {
            let slice = empty.as_byte_slice().unwrap();
            assert!(slice.is_empty());
            assert_eq!(empty.as_str().unwrap(), "");
        }

        let null_non_empty = FFISlice {
            ptr: std::ptr::null(),
            len: 10,
        };
        unsafe {
            assert!(null_non_empty.as_byte_slice().is_none());
            assert!(null_non_empty.as_str().is_err());
        }
    }

    #[test]
    fn test_ffi_slice_utf8_conversion() {
        let data = b"Hello, Hexing Unit!";
        let slice = FFISlice {
            ptr: data.as_ptr(),
            len: data.len() as u64,
        };
        unsafe {
            assert_eq!(slice.as_byte_slice().unwrap(), data);
            assert_eq!(slice.as_str().unwrap(), "Hello, Hexing Unit!");
        }

        let invalid_utf8 = [0xFF, 0xFE, 0xFD];
        let slice_invalid = FFISlice {
            ptr: invalid_utf8.as_ptr(),
            len: invalid_utf8.len() as u64,
        };
        unsafe {
            assert!(slice_invalid.as_str().is_err());
        }
    }

    #[test]
    fn test_struct_sizes_and_alignments() {
        assert_eq!(std::mem::size_of::<FFISlice>(), 16);
        assert_eq!(std::mem::align_of::<FFISlice>(), 8);

        assert_eq!(std::mem::size_of::<FFIMatchRange>(), 24);
        assert_eq!(std::mem::align_of::<FFIMatchRange>(), 8);

        assert_eq!(std::mem::size_of::<FFIPaneWidthKind>(), 1);

        assert_eq!(std::mem::size_of::<FFIPaneMetadata>(), 48);
        assert_eq!(std::mem::align_of::<FFIPaneMetadata>(), 8);

        assert_eq!(std::mem::size_of::<FFIPluginManifest>(), 80);
        assert_eq!(std::mem::align_of::<FFIPluginManifest>(), 8);

        assert_eq!(std::mem::size_of::<FFIPluginVTable>(), 104);
        assert_eq!(std::mem::align_of::<FFIPluginVTable>(), 8);
    }
}
