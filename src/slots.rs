//! Multi-file `SlotManager` (1 Focus Depth Slot + N Ambient Width Slots) and
//! per-slot private-RAM `PinnedRegion` slices with global `--max-memory` accounting.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use crate::backing::{BackingConfig, BackingKind, FileBacking, FileFingerprint, FreshnessStatus};
use crate::buffered_file::{BufferedFileView, HexSymbolTransformer, PlainTextTransformer};
use crate::config::{
    ViewMode, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::search::GrepSearchState;
use crate::transformer::ViewTransformer;
use crate::{Error, Result};

/// Stable identifier for an open file slot (`s1`, `s2`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SlotId(pub u64);

impl SlotId {
    /// Parses a slot identifier from `"s1"` or `"1"` (must be `>= 1`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let digits = trimmed
            .strip_prefix('s')
            .or_else(|| trimmed.strip_prefix('S'))
            .unwrap_or(trimmed);
        let value = digits.parse::<u64>().ok()?;
        (value > 0).then_some(Self(value))
    }
}

impl fmt::Display for SlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "s{}", self.0)
    }
}

/// Stable identifier for a pinned private-RAM slice (`p1`, `p2`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinId(pub u64);

impl PinId {
    /// Parses a pin identifier from `"p1"` or `"1"` (must be `>= 1`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let digits = trimmed
            .strip_prefix('p')
            .or_else(|| trimmed.strip_prefix('P'))
            .unwrap_or(trimmed);
        let value = digits.parse::<u64>().ok()?;
        (value > 0).then_some(Self(value))
    }
}

impl fmt::Display for PinId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p{}", self.0)
    }
}

/// Private-RAM slice pinned from any backing mode (`HeapSnapshot`, `Mmap`, or `PagedPread`)
/// for zero-syscall, SIGBUS-immune inspection and cross-file comparison.
#[derive(Debug, Clone)]
pub struct PinnedRegion {
    pub id: PinId,
    pub offset: u64,
    pub len: usize,
    pub data: Arc<[u8]>,
    pub captured_fingerprint: FileFingerprint,
    pub label: Option<String>,
}

impl PinnedRegion {
    /// Returns true if `[start, start + len)` lies completely within this pinned slice.
    #[inline]
    pub fn contains_range(&self, start: u64, len: usize) -> bool {
        let end = match start.checked_add(len as u64) {
            Some(v) => v,
            None => return false,
        };
        let pin_end = self.offset.saturating_add(self.len as u64);
        start >= self.offset && end <= pin_end
    }

    /// Borrows the exact sub-slice covering `[start, start + len)` from private RAM.
    #[inline]
    pub fn slice(&self, start: u64, len: usize) -> Option<&[u8]> {
        if !self.contains_range(start, len) {
            return None;
        }
        let rel_start = usize::try_from(start.saturating_sub(self.offset)).ok()?;
        let rel_end = rel_start.checked_add(len)?;
        self.data.get(rel_start..rel_end)
    }

    /// Returns true if the underlying file's live `(len, mtime)` differs from capture time.
    #[inline]
    pub fn is_stale(&self, current: &FileFingerprint) -> bool {
        &self.captured_fingerprint != current
    }

    /// Builds a lightweight summary for TOON v4.4 and TUI status reporting.
    pub fn summary(&self, current: Option<&FileFingerprint>) -> PinSummary {
        let stale = current.map(|fp| self.is_stale(fp)).unwrap_or(false);
        PinSummary {
            id: self.id,
            offset: self.offset,
            len: self.len,
            label: self.label.clone(),
            stale,
        }
    }
}

/// Compact metadata view of a [`PinnedRegion`] for TOON/MCP and UI inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinSummary {
    pub id: PinId,
    pub offset: u64,
    pub len: usize,
    pub label: Option<String>,
    pub stale: bool,
}

/// Result returned by [`SlotManager::open_slot`] describing reuse, focus, and evictions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSlotResult {
    pub slot_id: SlotId,
    pub reused: bool,
    pub focused: bool,
    pub backing: BackingKind,
    pub file_size: u64,
    pub cursor_offset: u64,
    pub stale: bool,
    pub evicted_slots: Vec<SlotId>,
}

/// Compact metadata snapshot of a [`FileSlot`] for `list_slots`, `file_info`, and TUI switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMetadata {
    pub id: SlotId,
    pub path: PathBuf,
    pub focused: bool,
    pub backing: BackingKind,
    pub file_size: u64,
    pub cursor_offset: u64,
    pub view_id: String,
    pub ram_bytes: u64,
    pub pinned_bytes: u64,
    pub pin_count: usize,
    pub stale: bool,
    pub pins: Vec<PinSummary>,
}

/// Per-file state container managed by [`SlotManager`].
///
/// Owns its [`BufferedFileView`] (with [`FileBacking`]), cursor, `view_mode`/`view_id`,
/// per-slot [`ViewTransformer`] (preserving C-ABI plugin state and scratch buffers),
/// persistent [`GrepSearchState`], and private-RAM [`PinnedRegion`] slices.
pub struct FileSlot {
    pub id: SlotId,
    pub path: PathBuf,
    pub view: BufferedFileView,
    pub cursor_offset: u64,
    pub view_mode: ViewMode,
    pub view_id: String,
    pub transformer: Option<Box<dyn ViewTransformer + Send + Sync>>,
    pub grep_state: GrepSearchState,
    pub pinned_regions: Vec<PinnedRegion>,
    pub last_used_seq: u64,
    pub stale: bool,
}

impl FileSlot {
    /// Returns the total private-RAM bytes held by all pinned slices on this slot.
    #[inline]
    pub fn pinned_bytes(&self) -> u64 {
        self.pinned_regions
            .iter()
            .fold(0u64, |acc, pin| acc.saturating_add(pin.len as u64))
    }

    /// Returns total private-RAM bytes attributed to this slot (`HeapSnapshot` + pins).
    #[inline]
    pub fn ram_bytes(&self) -> u64 {
        let backing_ram = self
            .view
            .backing()
            .map(|b| b.ram_bytes())
            .unwrap_or(0);
        backing_ram.saturating_add(self.pinned_bytes())
    }

    /// Returns the concrete active [`BackingKind`] of this slot.
    #[inline]
    pub fn backing_kind(&self) -> BackingKind {
        self.view
            .backing_kind()
            .unwrap_or(BackingKind::PagedPread)
    }

    /// Returns the tracked byte length of the open file.
    #[inline]
    pub fn file_size(&self) -> u64 {
        self.view.file_size().unwrap_or(0)
    }

    /// Looks up a covering [`PinnedRegion`] for `[start, start + len)` in private RAM.
    #[inline]
    pub fn find_pinned_slice(&self, start: u64, len: usize) -> Option<&[u8]> {
        for pin in &self.pinned_regions {
            if let Some(bytes) = pin.slice(start, len) {
                return Some(bytes);
            }
        }
        None
    }

    /// Returns the active viewport bytes, preferring a covering [`PinnedRegion`]
    /// for zero-syscall reads before falling back to [`BufferedFileView::active_bytes`].
    #[inline]
    pub fn active_viewport_bytes(&self) -> &[u8] {
        let start = self.view.viewport_start_offset();
        let len = self.view.active_bytes_len();
        if len > 0 {
            if let Some(pinned) = self.find_pinned_slice(start, len) {
                return pinned;
            }
        }
        self.view.active_bytes()
    }

    /// Positions and sizes the slot's viewport at `start_offset`.
    ///
    /// If a [`PinnedRegion`] covers `[start_offset, start_offset + desired)`, updates the
    /// viewport directly from private RAM with zero disk syscalls; otherwise delegates to
    /// [`BufferedFileView`] (which guards `Mmap` via `guard_before_read()`).
    pub fn sync_viewport_to(&mut self, start_offset: u64, cols: usize, rows: usize) -> Result<()> {
        let desired_size = cols.saturating_mul(rows);
        let file_len = self.file_size();
        let max_start = file_len.saturating_sub(desired_size as u64);
        let clamped_start = start_offset.min(max_start);
        let remaining = file_len.saturating_sub(clamped_start);
        let desired_bytes = (desired_size as u64).min(remaining) as usize;

        if desired_bytes > 0 {
            if let Some(pinned_arc_range) = self.find_pinned_copy_bounds(clamped_start, desired_bytes) {
                let (pin_idx, rel_start, rel_end) = pinned_arc_range;
                let data = Arc::clone(&self.pinned_regions[pin_idx].data);
                self.view.set_view_dimensions_no_io(cols, rows);
                self.view.sync_viewport_from_slice(clamped_start, &data[rel_start..rel_end]);
                return Ok(());
            }
        }

        if cols > 0 && rows > 0 {
            self.view.resize(cols, rows);
        }
        self.view.set_viewport_start(clamped_start)
    }

    fn find_pinned_copy_bounds(&self, start: u64, len: usize) -> Option<(usize, usize, usize)> {
        for (idx, pin) in self.pinned_regions.iter().enumerate() {
            if pin.contains_range(start, len) {
                let rel_start = usize::try_from(start.saturating_sub(pin.offset)).ok()?;
                let rel_end = rel_start.checked_add(len)?;
                if rel_end <= pin.data.len() {
                    return Some((idx, rel_start, rel_end));
                }
            }
        }
        None
    }

    /// Ensures this slot holds a live [`ViewTransformer`] (lazily constructing the built-in
    /// transformer matching `self.view_mode` if none is installed).
    pub fn ensure_transformer(&mut self) -> &mut (dyn ViewTransformer + Send + Sync) {
        let mode = self.view_mode;
        let view_id = &mut self.view_id;
        self.transformer
            .get_or_insert_with(|| {
                let created: Box<dyn ViewTransformer + Send + Sync> = match mode {
                    ViewMode::Hex => Box::new(HexSymbolTransformer::new()),
                    ViewMode::PlainText => Box::new(PlainTextTransformer::new()),
                };
                *view_id = created.id().to_string();
                created
            })
            .as_mut()
    }

    /// Transforms this slot's viewport using its own per-slot `ViewTransformer`
    /// without mutating Focus Slot engine state. Prefers covering `PinnedRegion` bytes.
    pub fn transform_ambient_view(&mut self, cols: usize, rows: usize) -> Result<&str> {
        let desired = cols.saturating_mul(rows);
        let cur_start = self.view.viewport_start_offset();
        let cur_end = cur_start.saturating_add(desired as u64);
        if self.view.view_size() != desired
            || self.cursor_offset < cur_start
            || self.cursor_offset >= cur_end
        {
            let cursor = self.cursor_offset;
            let aligned = self.ensure_transformer().align_to_row_start(cursor, cols);
            self.sync_viewport_to(aligned, cols, rows)?;
        }
        let _ = self.ensure_transformer();
        let start_offset = self.view.viewport_start_offset();
        let len = self.view.active_bytes_len();
        let bytes: &[u8] = if len > 0 {
            self.pinned_regions
                .iter()
                .find_map(|pin| pin.slice(start_offset, len))
                .unwrap_or_else(|| self.view.active_bytes())
        } else {
            self.view.active_bytes()
        };
        if let Some(transformer) = self.transformer.as_deref_mut() {
            transformer.transform(
                bytes,
                cols,
                start_offset,
                self.cursor_offset,
                &self.grep_state.matches,
                self.grep_state.active_match_index,
            )?;
            return Ok(transformer.get_agent_representation());
        }
        Ok("")
    }

    /// Returns `(buffer_data, buffer_start_offset, buffer_size)` for bounded synchronous search.
    /// Zero-copy `Arc` clone for `HeapSnapshot`; bounded positional window for `Mmap`/`PagedPread`.
    pub fn search_window(&self, start_offset: u64, max_bytes: usize) -> (Arc<Vec<u8>>, u64, usize) {
        if let Some(backing) = self.view.backing() {
            if let Some(snap) = backing.shared_snapshot() {
                let len = snap.len();
                return (snap, 0, len);
            }
            let file_len = backing.file_size();
            let clamped = start_offset.min(file_len);
            let remaining = file_len.saturating_sub(clamped);
            let cap = (max_bytes as u64).min(remaining) as usize;
            if cap == 0 {
                return (Arc::new(Vec::new()), clamped, 0);
            }
            let mut buf = vec![0u8; cap];
            let read_n = backing.read_chunk_at(clamped, &mut buf).unwrap_or(0);
            buf.truncate(read_n);
            return (Arc::new(buf), clamped, read_n);
        }
        (
            self.view.shared_buffer(),
            self.view.buffer_offset(),
            self.view.buffer_loaded_size(),
        )
    }

    /// Probes live disk metadata on the slot's backing and synchronizes `self.stale`.
    pub fn check_freshness(&mut self) -> Result<FreshnessStatus> {
        let Some(backing) = self.view.backing_mut() else {
            return Ok(FreshnessStatus::Fresh);
        };
        let status = backing.check_freshness()?;
        self.stale = backing.is_stale();
        let file_len = backing.file_size();
        if file_len == 0 {
            self.cursor_offset = 0;
        } else if self.cursor_offset >= file_len {
            self.cursor_offset = file_len.saturating_sub(1);
        }
        Ok(status)
    }

    /// Produces a [`SlotMetadata`] snapshot describing this slot and its pins.
    pub fn summary(&self, is_focus: bool) -> SlotMetadata {
        let current_fp = self.view.backing().map(|b| b.live_fingerprint());
        let pins: Vec<PinSummary> = self
            .pinned_regions
            .iter()
            .map(|p| p.summary(current_fp))
            .collect();
        let stale = self.stale
            || self.view.backing().map(|b| b.is_stale()).unwrap_or(false);
        SlotMetadata {
            id: self.id,
            path: self.path.clone(),
            focused: is_focus,
            backing: self.backing_kind(),
            file_size: self.file_size(),
            cursor_offset: self.cursor_offset,
            view_id: self.view_id.clone(),
            ram_bytes: self.ram_bytes(),
            pinned_bytes: self.pinned_bytes(),
            pin_count: self.pinned_regions.len(),
            stale,
            pins,
        }
    }
}

/// Manages open file slots under the Focus Depth (1) + Ambient Width (N) architecture,
/// enforcing canonical path reuse, tiered LRU eviction, and global `--max-memory` budgets.
pub struct SlotManager {
    slots: Vec<FileSlot>,
    focus_id: Option<SlotId>,
    next_slot_id: u64,
    next_pin_id: u64,
    lru_clock: u64,
    max_open_slots: usize,
    max_memory_bytes: u64,
}

impl SlotManager {
    /// Creates an empty `SlotManager` bounded by `max_open_slots` and `max_memory_bytes`.
    pub fn new(max_open_slots: usize, max_memory_bytes: u64) -> Self {
        Self {
            slots: Vec::new(),
            focus_id: None,
            next_slot_id: 1,
            next_pin_id: 1,
            lru_clock: 0,
            max_open_slots: max_open_slots.max(1),
            max_memory_bytes,
        }
    }

    /// Updates the global private-RAM cap (e.g., when CLI `--max-memory` config is applied).
    #[inline]
    pub fn set_memory_budget(&mut self, max_memory_bytes: u64) {
        self.max_memory_bytes = max_memory_bytes;
    }

    /// Returns the configured global private-RAM cap in bytes.
    #[inline]
    pub fn memory_budget(&self) -> u64 {
        self.max_memory_bytes
    }

    /// Returns the sum of private RAM held across all open slots (`HeapSnapshot` + pins).
    pub fn total_ram_bytes(&self) -> u64 {
        self.slots
            .iter()
            .fold(0u64, |acc, slot| acc.saturating_add(slot.ram_bytes()))
    }

    /// Returns the number of currently open slots.
    #[inline]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns true if no slots are open.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Returns the currently focused [`SlotId`], if any.
    #[inline]
    pub fn focus_id(&self) -> Option<SlotId> {
        self.focus_id
    }

    /// Borrows the currently focused [`FileSlot`].
    pub fn focus_slot_ref(&self) -> Option<&FileSlot> {
        let fid = self.focus_id?;
        self.slots.iter().find(|s| s.id == fid)
    }

    /// Mutably borrows the currently focused [`FileSlot`].
    pub fn focus_slot_mut(&mut self) -> Option<&mut FileSlot> {
        let fid = self.focus_id?;
        self.slots.iter_mut().find(|s| s.id == fid)
    }

    /// Resolves `Some(slot_id)` to that slot or `None` to the active Focus slot.
    pub fn resolve_target(&self, slot_id: Option<SlotId>) -> Result<&FileSlot> {
        let target = slot_id.or(self.focus_id).ok_or(Error::NoFileDataLoaded)?;
        self.slots
            .iter()
            .find(|s| s.id == target)
            .ok_or_else(|| Error::InvalidOperation(format!("Unknown slot_id '{}'", target)))
    }

    /// Mutably resolves `Some(slot_id)` to that slot or `None` to the active Focus slot.
    pub fn resolve_target_mut(&mut self, slot_id: Option<SlotId>) -> Result<&mut FileSlot> {
        let target = slot_id.or(self.focus_id).ok_or(Error::NoFileDataLoaded)?;
        self.slots
            .iter_mut()
            .find(|s| s.id == target)
            .ok_or_else(|| Error::InvalidOperation(format!("Unknown slot_id '{}'", target)))
    }

    fn next_clock(&mut self) -> u64 {
        self.lru_clock = self.lru_clock.saturating_add(1);
        self.lru_clock
    }

    /// Finds the index of the least-recently-used evictable slot, excluding up to two protected IDs.
    fn find_lru_evictable_index(
        &self,
        protected_a: Option<SlotId>,
        protected_b: Option<SlotId>,
        prefer_with_ram: bool,
    ) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            if Some(slot.id) == protected_a || Some(slot.id) == protected_b {
                continue;
            }
            if prefer_with_ram && slot.ram_bytes() == 0 {
                continue;
            }
            match best {
                None => best = Some((idx, slot.last_used_seq)),
                Some((_, best_seq)) if slot.last_used_seq < best_seq => {
                    best = Some((idx, slot.last_used_seq));
                }
                _ => {}
            }
        }
        best.map(|(idx, _)| idx)
    }

    /// Evicts least-recently-used Ambient slots until `total_ram_bytes() + needed_bytes`
    /// fits within `max_memory_bytes`. Never evicts `protected`.
    pub fn enforce_memory_budget(
        &mut self,
        needed_bytes: u64,
        protected: Option<SlotId>,
    ) -> Result<Vec<SlotId>> {
        self.enforce_memory_budget_excluding(needed_bytes, protected, None)
    }

    fn enforce_memory_budget_excluding(
        &mut self,
        needed_bytes: u64,
        protected_a: Option<SlotId>,
        protected_b: Option<SlotId>,
    ) -> Result<Vec<SlotId>> {
        let mut evicted = Vec::new();
        if needed_bytes == 0 || self.max_memory_bytes == 0 {
            return Ok(evicted);
        }

        while self.total_ram_bytes().saturating_add(needed_bytes) > self.max_memory_bytes {
            let Some(idx) = self.find_lru_evictable_index(protected_a, protected_b, true) else {
                break;
            };
            let removed = self.slots.remove(idx);
            if self.focus_id == Some(removed.id) {
                self.focus_id = None;
            }
            evicted.push(removed.id);
        }

        if self.total_ram_bytes().saturating_add(needed_bytes) > self.max_memory_bytes {
            return Err(Error::InvalidOperation(format!(
                "Memory budget exceeded: need {} bytes with {} bytes in use (limit {} bytes)",
                needed_bytes,
                self.total_ram_bytes(),
                self.max_memory_bytes
            )));
        }
        Ok(evicted)
    }

    fn reopen_slot_backing_in_place(
        &mut self,
        slot_id: SlotId,
        config: &BackingConfig,
        focus: bool,
    ) -> Result<Vec<SlotId>> {
        let idx = self
            .slots
            .iter()
            .position(|s| s.id == slot_id)
            .ok_or(Error::NoFileDataLoaded)?;
        let path = self.slots[idx].path.clone();
        let new_backing = FileBacking::open(&path, config)?;
        let old_ram = self.slots[idx]
            .view
            .backing()
            .map(|b| b.ram_bytes())
            .unwrap_or(0);
        let extra_ram = new_backing.ram_bytes().saturating_sub(old_ram);
        let protected_focus = if focus { None } else { self.focus_id };
        let evicted =
            self.enforce_memory_budget_excluding(extra_ram, Some(slot_id), protected_focus)?;

        let cur_idx = self
            .slots
            .iter()
            .position(|s| s.id == slot_id)
            .ok_or(Error::NoFileDataLoaded)?;
        let view_size = self.slots[cur_idx].view.view_size();
        let file_len = new_backing.file_size();
        let clamped = if file_len > 0 {
            self.slots[cur_idx].cursor_offset.min(file_len.saturating_sub(1))
        } else {
            0
        };
        self.slots[cur_idx].view = BufferedFileView::from_backing(new_backing, view_size, clamped)?;
        self.slots[cur_idx].cursor_offset = clamped;
        self.slots[cur_idx].stale = false;
        Ok(evicted)
    }

    fn reuse_existing_slot(
        &mut self,
        idx: usize,
        offset: Option<u64>,
        config: &BackingConfig,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        let slot_id = self.slots[idx].id;
        let _ = self.slots[idx].check_freshness();
        let evicted_slots = if !config.mode.matches_kind(self.slots[idx].backing_kind()) {
            self.reopen_slot_backing_in_place(slot_id, config, focus)?
        } else {
            Vec::new()
        };

        let cur_idx = self
            .slots
            .iter()
            .position(|s| s.id == slot_id)
            .ok_or(Error::NoFileDataLoaded)?;
        let seq = self.next_clock();
        let slot = &mut self.slots[cur_idx];
        slot.last_used_seq = seq;

        if let Some(req_offset) = offset {
            let file_len = slot.file_size();
            let clamped = if file_len > 0 { req_offset.min(file_len.saturating_sub(1)) } else { 0 };
            slot.cursor_offset = clamped;
            slot.view.set_viewport_start(clamped)?;
        }
        if focus {
            self.focus_id = Some(slot_id);
        }
        let slot = &self.slots[cur_idx];
        Ok(OpenSlotResult {
            slot_id,
            reused: true,
            focused: self.focus_id == Some(slot_id),
            backing: slot.backing_kind(),
            file_size: slot.file_size(),
            cursor_offset: slot.cursor_offset,
            stale: slot.stale,
            evicted_slots,
        })
    }

    fn evict_ambient_for_slot_cap(&mut self, protected: Option<SlotId>) -> Result<Vec<SlotId>> {
        let mut evicted = Vec::new();
        while self.slots.len() >= self.max_open_slots {
            let Some(evict_idx) = self.find_lru_evictable_index(protected, None, false) else {
                return Err(Error::InvalidOperation(format!(
                    "Maximum open slots ({}) reached with no evictable ambient slot",
                    self.max_open_slots
                )));
            };
            let removed = self.slots.remove(evict_idx);
            if self.focus_id == Some(removed.id) {
                self.focus_id = None;
            }
            evicted.push(removed.id);
        }
        Ok(evicted)
    }

    /// Opens `path` into a slot, reusing an existing open slot with matching canonical path,
    /// enforcing slot-count and global RAM budgets via LRU ambient eviction.
    pub fn open_slot(
        &mut self,
        path: PathBuf,
        offset: Option<u64>,
        config: &BackingConfig,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        if let Some(existing_idx) = self.slots.iter().position(|s| s.path == path) {
            return self.reuse_existing_slot(existing_idx, offset, config, focus);
        }

        let backing = FileBacking::open(&path, config)?;
        let needed_ram = backing.ram_bytes();
        let protected = if focus { None } else { self.focus_id };

        let mut evicted_slots = self.evict_ambient_for_slot_cap(protected)?;
        evicted_slots.extend(self.enforce_memory_budget(needed_ram, protected)?);

        let file_size = backing.file_size();
        let initial_cursor = match offset {
            Some(off) if file_size > 0 => off.min(file_size.saturating_sub(1)),
            _ => 0,
        };
        let backing_kind = backing.backing_kind();
        let view = BufferedFileView::from_backing(backing, 0, initial_cursor)?;

        let slot_id = SlotId(self.next_slot_id);
        self.next_slot_id = self.next_slot_id.saturating_add(1);
        let seq = self.next_clock();
        let should_focus = focus || self.focus_id.is_none();

        self.slots.push(FileSlot {
            id: slot_id,
            path,
            view,
            cursor_offset: initial_cursor,
            view_mode: ViewMode::Hex,
            view_id: TRANSFORMER_ID_HEX_SYMBOL.to_string(),
            transformer: Some(Box::new(HexSymbolTransformer::new())),
            grep_state: GrepSearchState::default(),
            pinned_regions: Vec::new(),
            last_used_seq: seq,
            stale: false,
        });
        if should_focus {
            self.focus_id = Some(slot_id);
        }

        Ok(OpenSlotResult {
            slot_id,
            reused: false,
            focused: should_focus,
            backing: backing_kind,
            file_size,
            cursor_offset: initial_cursor,
            stale: false,
            evicted_slots,
        })
    }

    /// Promotes `slot_id` to the active Focus Slot and probes its disk freshness.
    pub fn focus_slot(&mut self, slot_id: SlotId) -> Result<()> {
        let idx = self
            .slots
            .iter()
            .position(|s| s.id == slot_id)
            .ok_or_else(|| Error::InvalidOperation(format!("Unknown slot_id '{}'", slot_id)))?;
        let seq = self.next_clock();
        self.slots[idx].last_used_seq = seq;
        let _ = self.slots[idx].check_freshness();
        self.focus_id = Some(slot_id);
        Ok(())
    }

    /// Cycles the active Focus Slot forward (`]s`) or backward (`[s`) across open slots.
    pub fn cycle_focus(&mut self, forward: bool) -> Option<SlotId> {
        if self.slots.len() <= 1 {
            return self.focus_id;
        }
        let cur_idx = self
            .focus_id
            .and_then(|fid| self.slots.iter().position(|s| s.id == fid))
            .unwrap_or(0);
        let next_idx = if forward {
            (cur_idx + 1) % self.slots.len()
        } else if cur_idx == 0 {
            self.slots.len() - 1
        } else {
            cur_idx - 1
        };
        let next_id = self.slots[next_idx].id;
        let _ = self.focus_slot(next_id);
        Some(next_id)
    }

    /// Closes `slot_id`, releasing its backing and pinned regions. If it was focused,
    /// promotes the most-recently-used remaining slot (or `None` if empty).
    pub fn close_slot(&mut self, slot_id: SlotId) -> Result<Option<SlotId>> {
        let idx = self
            .slots
            .iter()
            .position(|s| s.id == slot_id)
            .ok_or_else(|| Error::InvalidOperation(format!("Unknown slot_id '{}'", slot_id)))?;
        self.slots.remove(idx);

        if self.focus_id == Some(slot_id) {
            let next_focus = self
                .slots
                .iter()
                .max_by_key(|s| s.last_used_seq)
                .map(|s| s.id);
            self.focus_id = next_focus;
            if let Some(fid) = next_focus {
                let _ = self.focus_slot(fid);
            }
        }
        Ok(self.focus_id)
    }

    /// Lists all open slots with the Focus slot first, followed by Ambient slots by MRU order.
    pub fn list_slots(&self) -> Vec<SlotMetadata> {
        let mut ordered: Vec<&FileSlot> = self.slots.iter().collect();
        let fid = self.focus_id;
        ordered.sort_by(|a, b| {
            let a_focus = Some(a.id) == fid;
            let b_focus = Some(b.id) == fid;
            b_focus
                .cmp(&a_focus)
                .then_with(|| b.last_used_seq.cmp(&a.last_used_seq))
        });
        ordered
            .into_iter()
            .map(|slot| slot.summary(Some(slot.id) == fid))
            .collect()
    }

    /// Copies `[offset, offset + len)` from the target slot into a private-RAM [`PinnedRegion`],
    /// enforcing global RAM budgets and capturing the file's `(len, mtime)` fingerprint.
    pub fn pin_region(
        &mut self,
        slot_id: Option<SlotId>,
        offset: u64,
        len: usize,
        label: Option<String>,
    ) -> Result<PinSummary> {
        if len == 0 {
            return Err(Error::InvalidOperation(
                "pin_region length must be greater than 0".to_string(),
            ));
        }
        let target_id = slot_id.or(self.focus_id).ok_or(Error::NoFileDataLoaded)?;
        let idx = self
            .slots
            .iter()
            .position(|s| s.id == target_id)
            .ok_or_else(|| Error::InvalidOperation(format!("Unknown slot_id '{}'", target_id)))?;

        let _ = self.slots[idx].check_freshness();
        let file_size = self.slots[idx].file_size();
        if offset >= file_size {
            return Err(Error::InvalidOperation(format!(
                "pin_region offset {} is at or beyond EOF ({})",
                offset, file_size
            )));
        }

        let actual_len = (len as u64).min(file_size.saturating_sub(offset)) as usize;
        let _ = self.enforce_memory_budget_excluding(
            actual_len as u64,
            self.focus_id,
            Some(target_id),
        )?;

        let idx = self
            .slots
            .iter()
            .position(|s| s.id == target_id)
            .ok_or(Error::NoFileDataLoaded)?;
        let seq = self.next_clock();
        self.slots[idx].last_used_seq = seq;

        let (buf, fingerprint) = {
            let backing = self.slots[idx]
                .view
                .backing()
                .ok_or(Error::NoFileDataLoaded)?;
            let mut raw = vec![0u8; actual_len];
            let read_n = backing.read_chunk_at(offset, &mut raw)?;
            raw.truncate(read_n);
            (raw, *backing.live_fingerprint())
        };

        let pin_id = PinId(self.next_pin_id);
        self.next_pin_id = self.next_pin_id.saturating_add(1);
        let pin = PinnedRegion {
            id: pin_id,
            offset,
            len: buf.len(),
            data: Arc::from(buf.into_boxed_slice()),
            captured_fingerprint: fingerprint,
            label,
        };
        let summary = pin.summary(Some(&fingerprint));
        self.slots[idx].pinned_regions.push(pin);
        Ok(summary)
    }

    /// Removes one specific `PinId` (or all pins if `pin_id` is `None`) on the target slot.
    pub fn unpin_region(
        &mut self,
        slot_id: Option<SlotId>,
        pin_id: Option<PinId>,
    ) -> Result<usize> {
        let slot = self.resolve_target_mut(slot_id)?;
        let before = slot.pinned_regions.len();
        match pin_id {
            Some(pid) => {
                slot.pinned_regions.retain(|p| p.id != pid);
                let removed = before.saturating_sub(slot.pinned_regions.len());
                if removed == 0 {
                    return Err(Error::InvalidOperation(format!(
                        "Pin '{}' not found on slot '{}'",
                        pid, slot.id
                    )));
                }
                Ok(removed)
            }
            None => {
                slot.pinned_regions.clear();
                Ok(before)
            }
        }
    }

    /// Installs a [`ViewTransformer`] onto a specific slot (used for both Focus and Ambient
    /// slots, preserving C-ABI plugin parity).
    pub fn set_slot_transformer(
        &mut self,
        slot_id: SlotId,
        transformer: Box<dyn ViewTransformer + Send + Sync>,
    ) -> Result<()> {
        let slot = self.resolve_target_mut(Some(slot_id))?;
        let view_id = transformer.id().to_string();
        if view_id == TRANSFORMER_ID_HEX_SYMBOL {
            slot.view_mode = ViewMode::Hex;
        } else if view_id == TRANSFORMER_ID_PLAIN_TEXT {
            slot.view_mode = ViewMode::PlainText;
        }
        slot.view_id = view_id;
        slot.transformer = Some(transformer);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backing::BackingMode;
    use std::io::Write;

    fn make_temp_file(dir: &std::path::Path, name: &str, data: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(data).unwrap();
        std::fs::canonicalize(&path).unwrap()
    }

    #[test]
    fn test_slot_and_pin_id_parsing() {
        assert_eq!(SlotId::parse("s1"), Some(SlotId(1)));
        assert_eq!(SlotId::parse("S42"), Some(SlotId(42)));
        assert_eq!(SlotId::parse("7"), Some(SlotId(7)));
        assert_eq!(SlotId::parse("s0"), None);
        assert_eq!(SlotId::parse("abc"), None);
        assert_eq!(SlotId(3).to_string(), "s3");

        assert_eq!(PinId::parse("p1"), Some(PinId(1)));
        assert_eq!(PinId::parse("P9"), Some(PinId(9)));
        assert_eq!(PinId::parse("2"), Some(PinId(2)));
        assert_eq!(PinId::parse("p0"), None);
        assert_eq!(PinId(5).to_string(), "p5");
    }

    #[test]
    fn test_open_reuse_preserves_cursor_and_honors_explicit_backing() {
        let dir = std::env::temp_dir().join("hexing_slots_reuse_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = make_temp_file(&dir, "a.bin", &vec![b'A'; 4096]);

        let mut mgr = SlotManager::new(8, 1024 * 1024);
        let pread_cfg = BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        };
        let r1 = mgr.open_slot(file_a.clone(), Some(512), &pread_cfg, true).unwrap();
        assert!(!r1.reused);
        assert_eq!(r1.slot_id, SlotId(1));
        assert_eq!(r1.cursor_offset, 512);
        assert_eq!(r1.backing, BackingKind::PagedPread);

        // Reopen with Auto & offset=None -> reuses SlotId, preserves cursor 512 & PagedPread
        let auto_cfg = BackingConfig::default();
        let r2 = mgr.open_slot(file_a.clone(), None, &auto_cfg, true).unwrap();
        assert!(r2.reused);
        assert_eq!(r2.slot_id, SlotId(1));
        assert_eq!(r2.cursor_offset, 512);
        assert_eq!(r2.backing, BackingKind::PagedPread);

        // Reopen with explicit Snapshot -> upgrades backing in-place keeping SlotId and cursor!
        let snap_cfg = BackingConfig {
            mode: BackingMode::Snapshot,
            ..Default::default()
        };
        let r3 = mgr.open_slot(file_a, None, &snap_cfg, true).unwrap();
        assert!(r3.reused);
        assert_eq!(r3.slot_id, SlotId(1));
        assert_eq!(r3.cursor_offset, 512);
        assert_eq!(r3.backing, BackingKind::HeapSnapshot);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_ambient_lru_eviction_protects_focus_slot() {
        let dir = std::env::temp_dir().join("hexing_slots_evict_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = make_temp_file(&dir, "f1.bin", &vec![1u8; 400]);
        let f2 = make_temp_file(&dir, "f2.bin", &vec![2u8; 400]);
        let f3 = make_temp_file(&dir, "f3.bin", &vec![3u8; 400]);

        // Cap at 900 bytes: fits 2 x 400-byte snapshots, 3rd must evict Ambient (s2), not Focus (s1).
        let mut mgr = SlotManager::new(8, 900);
        let snap_cfg = BackingConfig {
            mode: BackingMode::Snapshot,
            ..Default::default()
        };

        let r1 = mgr.open_slot(f1, None, &snap_cfg, true).unwrap();
        let r2 = mgr.open_slot(f2, None, &snap_cfg, false).unwrap();
        assert_eq!(mgr.focus_id(), Some(r1.slot_id));
        assert_eq!(mgr.total_ram_bytes(), 800);

        let r3 = mgr.open_slot(f3, None, &snap_cfg, false).unwrap();
        assert_eq!(r3.evicted_slots, vec![r2.slot_id]);
        assert_eq!(mgr.focus_id(), Some(r1.slot_id));
        assert!(mgr.resolve_target(Some(r1.slot_id)).is_ok());
        assert!(mgr.resolve_target(Some(r2.slot_id)).is_err());
        assert!(mgr.resolve_target(Some(r3.slot_id)).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_pin_region_serves_private_ram_and_detects_staleness() {
        let dir = std::env::temp_dir().join("hexing_slots_pin_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let payload = b"HEADER_0123456789_PAYLOAD_ABCDEFGH";
        let f1 = make_temp_file(&dir, "data.bin", payload);

        let mut mgr = SlotManager::new(8, 64 * 1024);
        let pread_cfg = BackingConfig {
            mode: BackingMode::PagedPread,
            ..Default::default()
        };
        let opened = mgr.open_slot(f1.clone(), Some(0), &pread_cfg, true).unwrap();
        assert_eq!(opened.backing, BackingKind::PagedPread);

        let pin = mgr
            .pin_region(Some(opened.slot_id), 7, 10, Some("digits".into()))
            .unwrap();
        assert_eq!(pin.id, PinId(1));
        assert_eq!(pin.len, 10);
        assert!(!pin.stale);

        let slot = mgr.resolve_target_mut(Some(opened.slot_id)).unwrap();
        assert_eq!(slot.pinned_bytes(), 10);
        assert_eq!(slot.find_pinned_slice(7, 10), Some(&b"0123456789"[..]));
        slot.sync_viewport_to(7, 10, 1).unwrap();
        assert_eq!(slot.active_viewport_bytes(), b"0123456789");

        // Mutate file on disk -> check_freshness flags pin stale without corrupting pinned bytes
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&f1).unwrap();
            f.write_all(b"MUTATED_BY_EXTERNAL_WRITER_99999999999").unwrap();
        }
        let _ = slot.check_freshness().unwrap();
        let summary = slot.summary(true);
        assert!(summary.stale);
        assert!(summary.pins[0].stale);
        assert_eq!(slot.find_pinned_slice(7, 10), Some(&b"0123456789"[..]));

        assert_eq!(mgr.unpin_region(Some(opened.slot_id), Some(pin.id)).unwrap(), 1);
        assert_eq!(mgr.resolve_target(Some(opened.slot_id)).unwrap().pinned_bytes(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_close_slot_promotes_mru_and_cycle_focus_wraps() {
        let dir = std::env::temp_dir().join("hexing_slots_cycle_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = make_temp_file(&dir, "1.bin", b"one");
        let f2 = make_temp_file(&dir, "2.bin", b"two");
        let f3 = make_temp_file(&dir, "3.bin", b"three");

        let mut mgr = SlotManager::new(8, 1024 * 1024);
        let cfg = BackingConfig::default();
        let s1 = mgr.open_slot(f1, None, &cfg, true).unwrap().slot_id;
        let s2 = mgr.open_slot(f2, None, &cfg, false).unwrap().slot_id;
        let s3 = mgr.open_slot(f3, None, &cfg, false).unwrap().slot_id;

        assert_eq!(mgr.cycle_focus(true), Some(s2));
        assert_eq!(mgr.cycle_focus(true), Some(s3));
        assert_eq!(mgr.cycle_focus(true), Some(s1));
        assert_eq!(mgr.cycle_focus(false), Some(s3));

        // Closing s3 (focused) promotes s1 (most recently touched before s3)
        let promoted = mgr.close_slot(s3).unwrap();
        assert_eq!(promoted, Some(s1));
        assert_eq!(mgr.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
