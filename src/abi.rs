//! C-ABI FFI boundary types, VTable definitions, and memory ownership structures
//! re-exported from the canonical `hexing-plugin-sdk` crate (Single Source of Truth).

pub use hexing_plugin_sdk::abi::*;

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
        assert_eq!(FFIStatus::BUDGET_EXCEEDED.0, 4);

        assert_eq!(FFIStatus::Ok.0, 0);
        assert_eq!(FFIStatus::Panic.0, 1);
        assert_eq!(FFIStatus::Error.0, 2);
        assert_eq!(FFIStatus::InvalidArg.0, 3);
        assert_eq!(FFIStatus::BudgetExceeded.0, 4);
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
        unsafe extern "C" fn dummy_transform(_: *mut std::ffi::c_void, _: *const u8, _: u64, _: u64, _: u64, _: u64, _: *const FFIMatchRange, _: u64, _: i64, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_line_count(_: *const std::ffi::c_void, out: *mut u64) -> FFIStatus { unsafe { *out = 0; }; FFIStatus::OK }
        unsafe extern "C" fn dummy_get_pane_line(_: *const std::ffi::c_void, _: u64, _: u64, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_get_agent_representation(_: *const std::ffi::c_void, _: *mut FFISlice) -> FFIStatus { FFIStatus::OK }
        unsafe extern "C" fn dummy_invoke_tool(_: *mut std::ffi::c_void, _: *const u8, _: u64, _: u64, _: FFISlice, _: FFISlice, _: *mut FFISlice, _: *const FFIByteSource) -> FFIStatus { FFIStatus::OK }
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

        assert_eq!(std::mem::size_of::<FFIByteSource>(), 32);
        assert_eq!(std::mem::align_of::<FFIByteSource>(), 8);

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
