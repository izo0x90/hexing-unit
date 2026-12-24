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
    if slug.is_empty() {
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
        if self.auto_budget {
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

    /// Registers an in-memory derived stream as a first-class [`FileSlot`] with a unique
    /// `derived://s{id}/{label}` virtual URI, enforcing global RAM and slot-count caps.
    pub fn open_derived_slot(
        &mut self,
        label: &str,
        data: Arc<Vec<u8>>,
        origin: SlotOrigin,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        let protected = if focus { None } else { self.focus_id };
        let needed_ram = data.len() as u64;
        self.validate_derived_slot_request(label, needed_ram, &origin, protected)?;

        let mut evicted_slots = self.enforce_memory_budget(needed_ram, protected)?;
        evicted_slots.extend(self.evict_ambient_for_slot_cap(protected)?);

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
