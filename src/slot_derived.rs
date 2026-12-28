//! In-memory derived slot registration (`derived://s{id}/{slug}`) on [`SlotManager`]
//! (Lego Stud 4: transform/decompress/extract plugins produce first-class slots).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::backing::{BackingConfig, ByteRange, FileBacking};
use crate::buffered_file::{BufferedFileView, HexSymbolTransformer};
use crate::config::{
    ViewMode, DERIVED_SLOT_URI_PREFIX, MAX_DERIVED_SLOT_LABEL_BYTES,
    MAX_DERIVED_SLOT_PRODUCER_BYTES, TRANSFORMER_ID_HEX_SYMBOL,
};

/// Returns `true` when `path` uses the synthetic in-memory derived slot URI scheme (`derived://`).
pub fn is_derived_uri(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|s| s.starts_with(DERIVED_SLOT_URI_PREFIX))
}
use crate::search::GrepSearchState;
use crate::slots::{sanitize_memory_budget, FileSlot, OpenSlotResult, SlotId, SlotManager};
use crate::{Error, Result};

/// Provenance metadata for an in-memory derived slot produced by a transform plugin
/// or host extraction operation (Lego Stud 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotOrigin {
    pub source_slot: Option<SlotId>,
    pub source_range: Option<ByteRange>,
    pub producer: String,
}

fn sanitize_derived_label(label: &str) -> String {
    let mut slug = String::with_capacity(label.len().min(MAX_DERIVED_SLOT_LABEL_BYTES));
    for ch in label.trim().chars() {
        if slug.len() >= MAX_DERIVED_SLOT_LABEL_BYTES {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            slug.push(ch);
        } else {
            slug.push('_');
        }
    }
    if slug.is_empty() || slug.bytes().all(|b| b == b'.') {
        "stream".to_string()
    } else {
        slug
    }
}

impl SlotManager {
    fn validate_derived_slot_request(
        &mut self,
        label: &str,
        needed_ram: u64,
        origin: &SlotOrigin,
        protected: Option<SlotId>,
        refresh_auto_budget: bool,
    ) -> Result<()> {
        if label.len() > MAX_DERIVED_SLOT_LABEL_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Derived slot label exceeds {} bytes",
                MAX_DERIVED_SLOT_LABEL_BYTES
            )));
        }
        if origin.producer.len() > MAX_DERIVED_SLOT_PRODUCER_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Derived slot producer exceeds {} bytes",
                MAX_DERIVED_SLOT_PRODUCER_BYTES
            )));
        }
        if refresh_auto_budget && self.auto_budget {
            let live = BackingConfig::default().with_live_available_memory();
            self.max_memory_bytes = sanitize_memory_budget(live.effective_memory_budget());
        }
        let protected_ram = self.protected_ram_bytes(protected, None);
        if protected_ram.saturating_add(needed_ram) > self.max_memory_bytes {
            return Err(Error::InvalidOperation(format!(
                "Memory budget exceeded: derived slot needs {} bytes with {} protected bytes in use (limit {} bytes)",
                needed_ram, protected_ram, self.max_memory_bytes
            )));
        }
        if self.slots.len() >= self.max_open_slots
            && self.find_lru_evictable_index(protected, None, false).is_none()
        {
            return Err(Error::InvalidOperation(format!(
                "Maximum open slots ({}) reached with no evictable ambient slot",
                self.max_open_slots
            )));
        }
        Ok(())
    }

    /// Pre-flights label/producer bounds, slot-cap headroom, and live RAM headroom before
    /// reading or decompressing bytes for a derived slot (refreshes `auto_budget` once).
    pub fn preflight_derived_slot_budget(
        &mut self,
        label: &str,
        producer: &str,
        focus: bool,
    ) -> Result<u64> {
        let protected = if focus { None } else { self.focus_id };
        if label.len() > MAX_DERIVED_SLOT_LABEL_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Derived slot label exceeds {} bytes",
                MAX_DERIVED_SLOT_LABEL_BYTES
            )));
        }
        if producer.len() > MAX_DERIVED_SLOT_PRODUCER_BYTES {
            return Err(Error::InvalidOperation(format!(
                "Derived slot producer exceeds {} bytes",
                MAX_DERIVED_SLOT_PRODUCER_BYTES
            )));
        }
        if self.auto_budget {
            let live = BackingConfig::default().with_live_available_memory();
            self.max_memory_bytes = sanitize_memory_budget(live.effective_memory_budget());
        }
        if self.slots.len() >= self.max_open_slots
            && self.find_lru_evictable_index(protected, None, false).is_none()
        {
            return Err(Error::InvalidOperation(format!(
                "Maximum open slots ({}) reached with no evictable ambient slot",
                self.max_open_slots
            )));
        }
        let protected_ram = self.protected_ram_bytes(protected, None);
        if protected_ram > self.max_memory_bytes {
            return Err(Error::InvalidOperation(format!(
                "Memory budget exceeded: {} protected bytes already exceed limit ({} bytes)",
                protected_ram, self.max_memory_bytes
            )));
        }
        Ok(self.max_memory_bytes - protected_ram)
    }

    /// Two-phase eviction for derived slots: always evicts LRU ambient slots (protecting
    /// `self.focus_id`) first, and only falls back to evicting the outgoing Focus Slot when
    /// `focus == true` and no ambient eviction suffices.
    fn evict_for_derived_slot(&mut self, needed_ram: u64, focus: bool) -> Result<Vec<SlotId>> {
        let mut evicted = Vec::new();
        while self.total_ram_bytes().saturating_add(needed_ram) > self.max_memory_bytes {
            let candidate = self
                .find_lru_evictable_index(self.focus_id, None, true)
                .or_else(|| {
                    if focus {
                        self.find_lru_evictable_index(None, None, true)
                    } else {
                        None
                    }
                });
            let Some(idx) = candidate else {
                return Err(Error::InvalidOperation(format!(
                    "Memory budget exceeded: cannot fit {} bytes within {} byte limit",
                    needed_ram, self.max_memory_bytes
                )));
            };
            evicted.push(self.slots.remove(idx).id);
        }
        while self.slots.len() >= self.max_open_slots {
            let candidate = self
                .find_lru_evictable_index(self.focus_id, None, false)
                .or_else(|| {
                    if focus {
                        self.find_lru_evictable_index(None, None, false)
                    } else {
                        None
                    }
                });
            let Some(idx) = candidate else {
                return Err(Error::InvalidOperation(format!(
                    "Maximum open slots ({}) reached with no evictable ambient slot",
                    self.max_open_slots
                )));
            };
            evicted.push(self.slots.remove(idx).id);
        }
        Ok(evicted)
    }

    /// Registers an in-memory derived stream as a first-class [`FileSlot`] with a unique
    /// `derived://s{id}/{label}` virtual URI, enforcing global RAM and slot-count caps.
    pub fn open_derived_slot(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        self.open_derived_slot_inner(label, data, origin, focus, true)
    }

    /// Variant called after `preflight_derived_slot_budget` already refreshed `auto_budget`,
    /// avoiding self-interference from the freshly allocated derived `data` buffer.
    pub(crate) fn open_derived_slot_prechecked(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        self.open_derived_slot_inner(label, data, origin, focus, false)
    }

    fn open_derived_slot_inner(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
        refresh_auto_budget: bool,
    ) -> Result<OpenSlotResult> {
        let protected = if focus { None } else { self.focus_id };
        let needed_ram = data.len() as u64;
        self.validate_derived_slot_request(
            label,
            needed_ram,
            &origin,
            protected,
            refresh_auto_budget,
        )?;
        let mut origin = origin;
        origin.producer = hexing_plugin_sdk::text::sanitize_single_line_text(&origin.producer);

        let evicted_slots = self.evict_for_derived_slot(needed_ram, focus)?;

        let slot_id = SlotId(self.next_slot_id);
        self.next_slot_id = self.next_slot_id.saturating_add(1);
        let virtual_path = PathBuf::from(format!(
            "{}{}/{}",
            DERIVED_SLOT_URI_PREFIX,
            slot_id,
            sanitize_derived_label(label)
        ));
        let backing = FileBacking::from_memory_bytes(virtual_path.clone(), data);
        let file_size = backing.file_size();
        let backing_kind = backing.backing_kind();
        let view = BufferedFileView::from_backing(backing, 0, 0)?;

        let seq = self.next_clock();
        let should_focus = focus || self.focus_id.is_none();
        self.slots.push(FileSlot {
            id: slot_id,
            path: virtual_path,
            view,
            cursor_offset: 0,
            view_mode: ViewMode::Hex,
            view_id: TRANSFORMER_ID_HEX_SYMBOL.to_string(),
            transformer: Some(Box::new(HexSymbolTransformer::with_width_mode(self.hex_width_mode))),
            grep_state: GrepSearchState::default(),
            pinned_regions: Vec::new(),
            last_used_seq: seq,
            stale: false,
            is_derived: true,
            origin: Some(origin),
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
            cursor_offset: 0,
            stale: false,
            is_derived: true,
            evicted_slots,
        })
    }
}

impl FileSlot {
    /// Positions and sizes the slot's viewport at `start_offset`.
    ///
    /// If a [`PinnedRegion`] covers `[start_offset, start_offset + desired)`, updates the
    /// viewport directly from private RAM with zero disk syscalls; otherwise delegates to
    /// [`BufferedFileView`] (which guards `Mmap` via `guard_before_read()`).
    pub fn sync_viewport_to(&mut self, start_offset: u64, cols: usize, rows: usize) -> Result<()> {
        let desired_size = cols.saturating_mul(rows);
        let file_len = self.file_size();
        let max_start = if self.view_mode == ViewMode::PlainText {
            file_len.saturating_sub(1)
        } else {
            file_len.saturating_sub(desired_size as u64)
        };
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
        if self.view_mode == ViewMode::PlainText {
            self.view.set_viewport_start_exact(clamped_start)
        } else {
            self.view.set_viewport_start(clamped_start)
        }
    }

    fn find_pinned_copy_bounds(&self, start: u64, len: usize) -> Option<(usize, usize, usize)> {
        if self.stale {
            return None;
        }
        let fp = self.view.backing().map(|b| b.live_fingerprint());
        self.pinned_regions.iter().enumerate().find_map(|(idx, pin)| {
            if fp.is_some_and(|f| pin.is_stale(f)) || !pin.contains_range(start, len) {
                return None;
            }
            let rel_start = usize::try_from(start.saturating_sub(pin.offset)).ok()?;
            let rel_end = rel_start.checked_add(len)?;
            (rel_end <= pin.data.len()).then_some((idx, rel_start, rel_end))
        })
    }
}
