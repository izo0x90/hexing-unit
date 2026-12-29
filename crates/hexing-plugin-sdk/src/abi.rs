//! Canonical C-ABI FFI boundary types, VTable definitions, and RAII slice guards
//! shared by the `hexing_unit` host and all dynamic C-ABI plugins.

use std::fmt;

pub const HEXING_ABI_VERSION: u32 = 3;

/// Bitflag on [`FFIByteSource::flags`] indicating the caller explicitly requested
/// a bounded `--length` / `length` scan window rather than full-file streaming.
pub const BYTE_SOURCE_FLAG_EXPLICIT_RANGE: u64 = 1 << 0;

#[repr(transparent)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FFIStatus(pub u32);

#[allow(non_upper_case_globals)]
impl FFIStatus {
    pub const OK: Self = Self(0);
    pub const PANIC: Self = Self(1);
    pub const ERROR: Self = Self(2);
    pub const INVALID_ARG: Self = Self(3);
    pub const BUDGET_EXCEEDED: Self = Self(4);

    pub const Ok: Self = Self::OK;
    pub const Panic: Self = Self::PANIC;
    pub const Error: Self = Self::ERROR;
    pub const InvalidArg: Self = Self::INVALID_ARG;
    pub const BudgetExceeded: Self = Self::BUDGET_EXCEEDED;
}

/// Host-supplied positional read callback passed across C-ABI v3 via [`FFIByteSource`].
///
/// Writes up to `out_len` bytes starting at `file_offset` into `out_ptr`, stores the
/// actual byte count read in `*out_read`, and returns [`FFIStatus::OK`],
/// [`FFIStatus::BUDGET_EXCEEDED`], [`FFIStatus::INVALID_ARG`], [`FFIStatus::ERROR`],
/// or [`FFIStatus::PANIC`].
pub type FFIReadAtFn = unsafe extern "C" fn(
    ctx: *const std::ffi::c_void,
    file_offset: u64,
    out_ptr: *mut u8,
    out_len: u64,
    out_read: *mut u64,
) -> FFIStatus;

/// Stack-scoped random-access byte source provided by the host during a single FFI call.
///
/// Intentionally `!Send` and `!Sync`: valid strictly for the duration of the enclosing
/// `transform` or `invoke_tool` call.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct FFIByteSource {
    pub ctx: *const std::ffi::c_void,
    pub total_len: u64,
    pub read_at: Option<FFIReadAtFn>,
    pub flags: u64,
}

impl FFIByteSource {
    pub const fn empty() -> Self {
        Self {
            ctx: std::ptr::null(),
            total_len: 0,
            read_at: None,
            flags: 0,
        }
    }

    pub const fn is_available(&self) -> bool {
        self.read_at.is_some() && !self.ctx.is_null()
    }
}

impl fmt::Debug for FFIByteSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FFIByteSource")
            .field("available", &self.is_available())
            .field("total_len", &self.total_len)
            .field("flags", &self.flags)
            .finish()
    }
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

    pub const fn from_static_bytes(bytes: &'static [u8]) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self {
                ptr: bytes.as_ptr(),
                len: bytes.len() as u64,
            }
        }
    }

    /// Creates a borrowed `FFISlice` from any `&str`, normalizing empty strings to `(null, 0)`.
    pub const fn from_str_borrowed(s: &str) -> Self {
        if s.is_empty() {
            Self::empty()
        } else {
            Self {
                ptr: s.as_ptr(),
                len: s.len() as u64,
            }
        }
    }

    pub const fn from_static_str(s: &'static str) -> Self {
        Self::from_static_bytes(s.as_bytes())
    }

    /// Converts `FFISlice` into a Rust byte slice if valid or empty.
    ///
    /// # Safety
    /// `ptr` must be valid for reads up to `len` bytes, or null when `len == 0`.
    pub unsafe fn as_byte_slice<'a>(&self) -> Option<&'a [u8]> {
        if self.len == 0 {
            return Some(&[]);
        }
        if self.ptr.is_null() {
            return None;
        }
        let len = usize::try_from(self.len).ok()?;
        if len > isize::MAX as usize {
            return None;
        }
        // SAFETY: Caller guarantees `self.ptr` is valid for `len` bytes and `len <= isize::MAX`.
        Some(unsafe { std::slice::from_raw_parts(self.ptr, len) })
    }

    /// Converts `FFISlice` into a Rust `&str` slice.
    ///
    /// # Safety
    /// `ptr` must be valid for reads up to `len` bytes, or null when `len == 0`.
    #[allow(invalid_from_utf8)]
    pub unsafe fn as_str<'a>(&self) -> Result<&'a str, std::str::Utf8Error> {
        let bytes = unsafe { self.as_byte_slice() }.ok_or_else(|| {
            match std::str::from_utf8(&[0xFF]) {
                Ok(_) => unreachable!(),
                Err(e) => e,
            }
        })?;
        std::str::from_utf8(bytes)
    }
}

pub const MATCH_RANGE_PADDING_LEN: usize = 7;
pub const PANE_METADATA_PADDING_LEN: usize = 6;
pub const PANE_KIND_HEADER: u8 = 0;
pub const PANE_KIND_CONTENT: u8 = 1;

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
    pub kind: u8,
    pub _padding: [u8; PANE_METADATA_PADDING_LEN],
}

unsafe impl Send for FFIPaneMetadata {}
unsafe impl Sync for FFIPaneMetadata {}

impl FFIPaneMetadata {
    pub const fn fixed(id: &'static str, header: &'static str, width: u64, is_header: bool) -> Self {
        Self {
            id: FFISlice::from_static_str(id),
            header: FFISlice::from_static_str(header),
            width_value: width,
            width_kind: FFIPaneWidthKind::FIXED,
            kind: if is_header {
                PANE_KIND_HEADER
            } else {
                PANE_KIND_CONTENT
            },
            _padding: [0; PANE_METADATA_PADDING_LEN],
        }
    }

    pub const fn proportional(
        id: &'static str,
        header: &'static str,
        weight: u64,
        is_header: bool,
    ) -> Self {
        Self {
            id: FFISlice::from_static_str(id),
            header: FFISlice::from_static_str(header),
            width_value: weight,
            width_kind: FFIPaneWidthKind::PROPORTIONAL,
            kind: if is_header {
                PANE_KIND_HEADER
            } else {
                PANE_KIND_CONTENT
            },
            _padding: [0; PANE_METADATA_PADDING_LEN],
        }
    }
}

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
    pub calculate_cols:
        unsafe extern "C" fn(inst: *const std::ffi::c_void, total_width: u64, out_cols: *mut u64) -> FFIStatus,
    pub align_to_row_start: unsafe extern "C" fn(
        inst: *const std::ffi::c_void,
        offset: u64,
        cols: u64,
        out_offset: *mut u64,
    ) -> FFIStatus,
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
        source: *const FFIByteSource,
    ) -> FFIStatus,
    pub line_count:
        unsafe extern "C" fn(inst: *const std::ffi::c_void, out_count: *mut u64) -> FFIStatus,
    pub get_pane_line: unsafe extern "C" fn(
        inst: *const std::ffi::c_void,
        pane_idx: u64,
        line_idx: u64,
        out: *mut FFISlice,
    ) -> FFIStatus,
    pub get_agent_representation:
        unsafe extern "C" fn(inst: *const std::ffi::c_void, out: *mut FFISlice) -> FFIStatus,
    pub invoke_tool: unsafe extern "C" fn(
        inst: *mut std::ffi::c_void,
        bytes_ptr: *const u8,
        bytes_len: u64,
        offset: u64,
        tool_name: FFISlice,
        args_json: FFISlice,
        out: *mut FFISlice,
        source: *const FFIByteSource,
    ) -> FFIStatus,
    pub free_slice: unsafe extern "C" fn(slice: *mut FFISlice),
    pub destroy: unsafe extern "C" fn(inst: *mut std::ffi::c_void) -> FFIStatus,
}

unsafe impl Send for FFIPluginVTable {}
unsafe impl Sync for FFIPluginVTable {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    #[test]
    fn test_abi_struct_layouts_and_field_offsets() {
        assert_eq!(HEXING_ABI_VERSION, 3);
        assert_eq!(size_of::<FFIStatus>(), 4);
        assert_eq!(align_of::<FFIStatus>(), 4);
        assert_eq!(FFIStatus::BUDGET_EXCEEDED.0, 4);
        assert_eq!(FFIStatus::BudgetExceeded, FFIStatus::BUDGET_EXCEEDED);
        assert_eq!(size_of::<FFIPaneWidthKind>(), 1);

        assert_eq!(size_of::<FFIByteSource>(), 32);
        assert_eq!(align_of::<FFIByteSource>(), 8);
        assert_eq!(offset_of!(FFIByteSource, ctx), 0);
        assert_eq!(offset_of!(FFIByteSource, total_len), 8);
        assert_eq!(offset_of!(FFIByteSource, read_at), 16);
        assert_eq!(offset_of!(FFIByteSource, flags), 24);

        assert_eq!(size_of::<FFISlice>(), 16);
        assert_eq!(align_of::<FFISlice>(), 8);
        assert_eq!(offset_of!(FFISlice, ptr), 0);
        assert_eq!(offset_of!(FFISlice, len), 8);

        assert_eq!(size_of::<FFIMatchRange>(), 24);
        assert_eq!(align_of::<FFIMatchRange>(), 8);
        assert_eq!(offset_of!(FFIMatchRange, start), 0);
        assert_eq!(offset_of!(FFIMatchRange, end), 8);
        assert_eq!(offset_of!(FFIMatchRange, is_active), 16);

        assert_eq!(size_of::<FFIPaneMetadata>(), 48);
        assert_eq!(align_of::<FFIPaneMetadata>(), 8);
        assert_eq!(offset_of!(FFIPaneMetadata, id), 0);
        assert_eq!(offset_of!(FFIPaneMetadata, header), 16);
        assert_eq!(offset_of!(FFIPaneMetadata, width_value), 32);
        assert_eq!(offset_of!(FFIPaneMetadata, width_kind), 40);
        assert_eq!(offset_of!(FFIPaneMetadata, kind), 41);

        assert_eq!(size_of::<FFIPluginManifest>(), 80);
        assert_eq!(align_of::<FFIPluginManifest>(), 8);
        assert_eq!(offset_of!(FFIPluginManifest, plugin_id), 0);
        assert_eq!(offset_of!(FFIPluginManifest, plugin_name), 16);
        assert_eq!(offset_of!(FFIPluginManifest, plugin_description), 32);
        assert_eq!(offset_of!(FFIPluginManifest, panes_ptr), 48);
        assert_eq!(offset_of!(FFIPluginManifest, panes_len), 56);
        assert_eq!(offset_of!(FFIPluginManifest, mcp_tool_json_schema), 64);

        assert_eq!(size_of::<FFIPluginVTable>(), 104);
        assert_eq!(align_of::<FFIPluginVTable>(), 8);
        assert_eq!(offset_of!(FFIPluginVTable, abi_version), 0);
        assert_eq!(offset_of!(FFIPluginVTable, manifest), 8);
        assert_eq!(offset_of!(FFIPluginVTable, create), 16);
        assert_eq!(offset_of!(FFIPluginVTable, destroy), 96);
    }
}
