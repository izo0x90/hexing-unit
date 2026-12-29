use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::backing::{BackingConfig, BackingMode, FreshnessStatus};
use crate::buffered_file::{
    BufferedFileView, HexSymbolTransformer, PlainTextTransformer,
};
use crate::config::{
    ViewMode, DEFAULT_MAX_OPEN_SLOTS, TRANSFORMER_ID_HEX_SYMBOL,
    TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::diff_stream::DiffRun;
use crate::search::{GrepSearchEngine, GrepSearchResult, GrepSearchState};
use crate::slots::{OpenSlotResult, SlotId, SlotManager};
use crate::transformer::{DiffHighlightRange, ViewTransformer};
use crate::{Error, Result};

/// Cached comparison state for navigating discovered diff runs across two open slots.
#[derive(Debug, Clone)]
pub struct CompareState {
    pub slot_a: SlotId,
    pub slot_b: SlotId,
    pub diffs: Vec<DiffRun>,
    pub active_diff_index: Option<usize>,
    pub next_offset_a: Option<u64>,
    pub next_offset_b: Option<u64>,
    pub remaining_len_a: u64,
    pub remaining_len_b: u64,
    pub tail_a_start: u64,
    pub tail_b_start: u64,
    pub tail_a_bytes: u64,
    pub tail_b_bytes: u64,
    pub done: bool,
    pub equal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    Ready,
    Loading { target_offset: u64 },
    Searching { query: String },
    ErrorBanner(String),
}

impl Default for EngineStatus {
    fn default() -> Self {
        EngineStatus::Ready
    }
}

impl fmt::Display for EngineStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineStatus::Ready => f.write_str("Ready"),
            EngineStatus::Loading { target_offset } => {
                write!(f, "Loading (offset {})", target_offset)
            }
            EngineStatus::Searching { query } => write!(f, "Searching ({})", query),
            EngineStatus::ErrorBanner(err) => write!(f, "Error: {}", err),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineSignal {
    Quit,
    MarkDirty,
    ToggleViewMode,
    SetViewMode(ViewMode),
    LoadFile(PathBuf),
    LoadFileAtOffset(PathBuf, u64),
    RequestSlide { row_delta: i64, byte_delta: i64 },
    JumpToOffset(u64),
    JumpToBufferTop,
    JumpToBufferBottom,
    CancelSearch,
}

/// Bounded raw byte slice returned by [`FileEngine::read_slot_slice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSliceRead {
    pub slot_id: SlotId,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub file_size: u64,
    pub stale: bool,
    pub eof: bool,
}

pub struct FileEngine {
    pub workspace_root: PathBuf,
    canonical_workspace_root: Option<PathBuf>,
    pub enforce_workspace_boundary: bool,
    pub slots: SlotManager,
    pub retained_capacity: usize,
    pub backing_config: BackingConfig,

    pub view_mode: ViewMode,
    pub hex_width_mode: crate::app_config::HexWidthMode,
    pub transformer: Box<dyn ViewTransformer + Send + Sync>,
    pub cursor_offset: u64,
    last_render_dims: (usize, usize),
    pub is_dirty: bool,
    pub status: EngineStatus,

    // Search & Compare Subsystems
    pub grep_state: GrepSearchState,
    pub grep_receiver: Option<Receiver<Result<GrepSearchResult>>>,
    pub grep_thread: Option<JoinHandle<()>>,
    pending_search_record_history: bool,
    pub compare_state: Option<CompareState>,
    pub(crate) diff_highlight_scratch: Vec<DiffHighlightRange>,

    // Workspace walker (replaces fff_search)
    pub workspace_walker: crate::workspace_walk::WorkspaceWalker,
}

impl Drop for FileEngine {
    fn drop(&mut self) {
        self.cancel_and_join_search();
    }
}

impl FileEngine {
    pub fn with_config(
        workspace_root: PathBuf,
        app_config: &crate::app_config::AppConfig,
    ) -> Self {
        let canonical_workspace_root = std::fs::canonicalize(&workspace_root).ok();
        let workspace_walker = crate::workspace_walk::WorkspaceWalker::new(
            workspace_root.clone(),
            app_config.workspace.clone(),
        );

        let backing_config = BackingConfig {
            heap_snapshot_threshold: app_config.backing.mmap_min_bytes,
            max_memory_bytes: Some(app_config.backing.max_ram_budget_bytes),
            ..BackingConfig::default()
        };
        let retained_capacity =
            usize::try_from(app_config.backing.max_ram_budget_bytes).unwrap_or(usize::MAX);
        let mut slots = SlotManager::new(
            DEFAULT_MAX_OPEN_SLOTS,
            backing_config.effective_memory_budget(),
        );
        slots.set_auto_budget(false);
        slots.hex_width_mode = app_config.tui.hex_width_mode;

        Self {
            workspace_root,
            canonical_workspace_root,
            enforce_workspace_boundary: true,
            slots,
            retained_capacity,
            backing_config,
            view_mode: ViewMode::Hex,
            hex_width_mode: app_config.tui.hex_width_mode,
            transformer: Box::new(HexSymbolTransformer::with_width_mode(app_config.tui.hex_width_mode)),
            cursor_offset: 0,
            last_render_dims: (0, 0),
            is_dirty: true,
            status: EngineStatus::Ready,
            grep_state: GrepSearchState::default(),
            grep_receiver: None,
            grep_thread: None,
            pending_search_record_history: false,
            compare_state: None,
            diff_highlight_scratch: Vec::new(),
            workspace_walker,
        }
    }

    pub fn new(workspace_root: PathBuf, retained_capacity: usize) -> Self {
        let canonical_workspace_root = std::fs::canonicalize(&workspace_root).ok();
        let workspace_walker = crate::workspace_walk::WorkspaceWalker::new(
            workspace_root.clone(),
            crate::app_config::WorkspaceConfig::default(),
        );

        let backing_config = BackingConfig {
            max_memory_bytes: (retained_capacity > 0).then_some(retained_capacity as u64),
            ..BackingConfig::default()
        };
        let mut slots = SlotManager::new(
            DEFAULT_MAX_OPEN_SLOTS,
            backing_config.effective_memory_budget(),
        );
        slots.set_auto_budget(backing_config.max_memory_bytes.is_none());

        Self {
            workspace_root,
            canonical_workspace_root,
            enforce_workspace_boundary: true,
            slots,
            retained_capacity,
            backing_config,
            view_mode: ViewMode::Hex,
            hex_width_mode: crate::app_config::HexWidthMode::default(),
            transformer: Box::new(HexSymbolTransformer::new()),
            cursor_offset: 0,
            last_render_dims: (0, 0),
            is_dirty: true,
            status: EngineStatus::Ready,
            grep_state: GrepSearchState::default(),
            grep_receiver: None,
            grep_thread: None,
            pending_search_record_history: false,
            compare_state: None,
            diff_highlight_scratch: Vec::new(),
            workspace_walker,
        }
    }

    pub fn status(&self) -> &EngineStatus {
        &self.status
    }

    pub fn set_status(&mut self, status: EngineStatus) {
        self.status = status;
    }

    pub fn set_workspace_boundary_enforcement(&mut self, enforce: bool) {
        self.enforce_workspace_boundary = enforce;
    }

    pub fn set_backing_config(&mut self, config: BackingConfig) {
        let budget = config.effective_memory_budget();
        let auto_budget = config.max_memory_bytes.is_none();
        self.backing_config = config;
        self.slots.set_memory_budget(budget);
        self.slots.set_auto_budget(auto_budget);
    }

    /// Clears `compare_state` if either compared slot has been closed, evicted, or marked stale.
    pub fn invalidate_stale_compare_state(&mut self) {
        let invalid = match &self.compare_state {
            Some(cs) => {
                let a_bad = self
                    .slots
                    .resolve_target(Some(cs.slot_a))
                    .map(|s| s.stale)
                    .unwrap_or(true);
                let b_bad = self
                    .slots
                    .resolve_target(Some(cs.slot_b))
                    .map(|s| s.stale)
                    .unwrap_or(true);
                a_bad || b_bad
            }
            None => false,
        };
        if invalid {
            self.clear_compare_state();
        }
    }

    /// Borrows the active Focus Slot's [`BufferedFileView`], if any slot is open.
    #[inline]
    pub fn active_view(&self) -> Option<&BufferedFileView> {
        self.slots.focus_slot_ref().map(|slot| &slot.view)
    }

    /// Mutably borrows the active Focus Slot's [`BufferedFileView`], if any slot is open.
    #[inline]
    pub fn active_view_mut(&mut self) -> Option<&mut BufferedFileView> {
        self.slots.focus_slot_mut().map(|slot| &mut slot.view)
    }

    /// Borrows the canonical path of the active Focus Slot, if any slot is open.
    #[inline]
    pub fn active_path(&self) -> Option<&Path> {
        self.slots.focus_slot_ref().map(|slot| slot.path.as_path())
    }

    /// Mirrors lightweight Focus Slot metadata (cursor, view mode/id) without cloning `grep_state`
    /// or removing `self.transformer`.
    pub fn sync_focus_slot_metadata(&mut self) {
        let cursor = self.cursor_offset;
        let view_mode = self.view_mode;
        let view_id = self.transformer.id().to_string();
        if let Some(slot) = self.slots.focus_slot_mut() {
            slot.cursor_offset = cursor;
            slot.view_mode = view_mode;
            slot.view_id = view_id;
        }
    }

    /// Persists live Focus Slot state (including the active `ViewTransformer` and `grep_state`)
    /// back into the focused [`crate::slots::FileSlot`] before switching focus.
    pub fn save_focus_slot_state(&mut self) {
        let Some(focus_id) = self.slots.focus_id() else {
            return;
        };
        let placeholder: Box<dyn ViewTransformer + Send + Sync> =
            Box::new(HexSymbolTransformer::with_width_mode(self.hex_width_mode));
        let live_transformer = std::mem::replace(&mut self.transformer, placeholder);
        let live_grep = std::mem::take(&mut self.grep_state);
        let cursor = self.cursor_offset;
        let view_mode = self.view_mode;
        let view_id = live_transformer.id().to_string();

        if let Ok(slot) = self.slots.resolve_target_mut(Some(focus_id)) {
            slot.cursor_offset = cursor;
            slot.view_mode = view_mode;
            slot.view_id = view_id;
            slot.transformer = Some(live_transformer);
            slot.grep_state = live_grep;
        }
    }

    /// Restores live Focus Slot mirror fields (cursor, view mode, `ViewTransformer`, `grep_state`)
    /// from the newly focused [`crate::slots::FileSlot`].
    pub fn load_focus_slot_state(&mut self) {
        self.last_render_dims = (0, 0);
        let Some(slot) = self.slots.focus_slot_mut() else {
            self.cursor_offset = 0;
            self.grep_state = GrepSearchState::default();
            return;
        };
        self.cursor_offset = slot.cursor_offset;
        self.view_mode = slot.view_mode;
        self.grep_state = std::mem::take(&mut slot.grep_state);
        let restored = slot.transformer.take().unwrap_or_else(|| match slot.view_mode {
            ViewMode::Hex => Box::new(HexSymbolTransformer::with_width_mode(self.hex_width_mode)),
            ViewMode::PlainText => Box::new(PlainTextTransformer::new()),
        });
        slot.view_id = restored.id().to_string();
        self.transformer = restored;
    }

    pub fn validate_path_within_workspace(&self, path: &Path) -> Result<PathBuf> {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        };
        if !self.enforce_workspace_boundary {
            return Ok(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
        let opaque_err = || {
            Error::InvalidOperation("File path is outside workspace or inaccessible".to_string())
        };
        let canonical_root = match &self.canonical_workspace_root {
            Some(root) => root.clone(),
            None => std::fs::canonicalize(&self.workspace_root).map_err(|_| opaque_err())?,
        };
        let canonical_target = std::fs::canonicalize(&candidate).map_err(|_| opaque_err())?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(opaque_err());
        }
        Ok(canonical_target)
    }

    pub fn open_file<P: AsRef<Path>>(&mut self, path: P) -> Result<()> {
        self.open_slot_with_options(path.as_ref(), None, None, None, true)?;
        Ok(())
    }

    pub fn open_file_at_offset<P: AsRef<Path>>(&mut self, path: P, offset: u64) -> Result<()> {
        self.open_slot_with_options(path.as_ref(), Some(offset), None, None, true)?;
        Ok(())
    }

    pub(crate) fn finish_slot_open(
        &mut self,
        result: &OpenSlotResult,
        saved_focus: bool,
        prev_focus: Option<SlotId>,
    ) {
        if result.focused {
            if !saved_focus && prev_focus.is_none() && !result.reused {
                self.cursor_offset = result.cursor_offset;
                self.last_render_dims = (0, 0);
                self.sync_focus_slot_metadata();
                if let Some(slot) = self.slots.focus_slot_mut() {
                    slot.transformer = None;
                }
            } else {
                self.load_focus_slot_state();
                self.cursor_offset = result.cursor_offset;
            }
            self.is_dirty = true;
            self.status = EngineStatus::Ready;
        } else if saved_focus {
            self.load_focus_slot_state();
        }
        self.invalidate_stale_compare_state();
    }

    /// Opens a workspace-validated file into a Focus or Ambient slot with optional per-call
    /// `offset`, `backing`, and `preload` overrides.
    pub fn open_slot_with_options(
        &mut self,
        path: &Path,
        offset: Option<u64>,
        backing_override: Option<BackingMode>,
        preload_override: Option<bool>,
        focus: bool,
    ) -> Result<OpenSlotResult> {
        let canonical_path = self.validate_path_within_workspace(path)?;
        let mut effective_config = self.backing_config.clone();
        if let Some(mode) = backing_override {
            effective_config.mode = mode;
        }
        if let Some(preload) = preload_override {
            effective_config.preload = preload;
        }

        let prev_focus = self.slots.focus_id();
        let reusing_current_focus = self
            .slots
            .focus_slot_ref()
            .is_some_and(|slot| !slot.is_derived() && slot.path == canonical_path);
        let will_touch_focus = focus || prev_focus.is_none() || reusing_current_focus;
        let saved_focus = if will_touch_focus && prev_focus.is_some() {
            self.cancel_and_join_search();
            self.save_focus_slot_state();
            true
        } else {
            false
        };

        let result = match self
            .slots
            .open_slot(canonical_path, offset, &effective_config, focus)
        {
            Ok(res) => res,
            Err(err) => {
                if saved_focus {
                    self.load_focus_slot_state();
                }
                return Err(err);
            }
        };

        self.finish_slot_open(&result, saved_focus, prev_focus);
        Ok(result)
    }

    /// Promotes `slot_id` to the active Focus Slot, losslessly saving the outgoing slot.
    pub fn focus_slot(&mut self, slot_id: SlotId) -> Result<()> {
        if self.slots.focus_id() == Some(slot_id) {
            if let Some(slot) = self.slots.focus_slot_mut() {
                let _ = slot.check_freshness();
                self.cursor_offset = slot.cursor_offset;
            }
            self.invalidate_stale_compare_state();
            return Ok(());
        }
        self.cancel_and_join_search();
        self.save_focus_slot_state();
        if let Err(err) = self.slots.focus_slot(slot_id) {
            self.load_focus_slot_state();
            return Err(err);
        }
        self.load_focus_slot_state();
        self.is_dirty = true;
        self.status = EngineStatus::Ready;
        Ok(())
    }

    /// Cycles the active Focus Slot forward (`]s`) or backward (`[s`).
    pub fn cycle_focus_slot(&mut self, forward: bool) -> Option<SlotId> {
        if self.slots.len() <= 1 {
            return self.slots.focus_id();
        }
        self.cancel_and_join_search();
        self.save_focus_slot_state();
        let next = self.slots.cycle_focus(forward);
        self.load_focus_slot_state();
        self.is_dirty = true;
        self.status = EngineStatus::Ready;
        next
    }

    /// Closes `slot_id`, promoting the MRU remaining slot if the Focus Slot was closed.
    pub fn close_slot(&mut self, slot_id: SlotId) -> Result<Option<SlotId>> {
        let closing_focus = self.slots.focus_id() == Some(slot_id);
        if closing_focus {
            self.cancel_and_join_search();
        }
        let next_focus = self.slots.close_slot(slot_id)?;
        if closing_focus {
            self.load_focus_slot_state();
            self.is_dirty = true;
            self.status = EngineStatus::Ready;
        }
        self.invalidate_stale_compare_state();
        Ok(next_focus)
    }

    /// Navigates the Focus Slot or an Ambient Slot to `target_offset` with unified
    /// clamp, row-alignment, viewport re-anchoring, and dirty-state semantics.
    pub fn navigate_slot_offset(
        &mut self,
        slot_id: Option<SlotId>,
        target_offset: u64,
        cols: usize,
        rows: usize,
    ) -> Result<(u64, u64, bool)> {
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        let eff_cols = cols.max(1);
        let eff_rows = rows.max(1);
        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let file_len = slot.file_size();
        let clamped = if file_len > 0 {
            target_offset.min(file_len.saturating_sub(1))
        } else {
            0
        };
        let aligned = if is_focus {
            self.transformer.align_to_row_start(clamped, eff_cols)
        } else {
            slot.ensure_transformer_with_width_mode(self.hex_width_mode).align_to_row_start(clamped, eff_cols)
        };
        slot.sync_viewport_to(aligned, eff_cols, eff_rows)?;
        slot.cursor_offset = clamped;
        if is_focus {
            self.cursor_offset = clamped;
            self.last_render_dims = (eff_cols, eff_rows);
            self.is_dirty = true;
            if matches!(self.status, EngineStatus::ErrorBanner(_)) {
                self.status = EngineStatus::Ready;
            }
        }
        Ok((clamped, file_len, clamped != target_offset))
    }

    /// Guards the target slot's backing against external truncation (`SIGBUS`) and ensures
    /// its viewport bytes are populated before passing slices into a C-ABI plugin tool.
    pub fn prepare_slot_for_plugin_read(
        &mut self,
        slot_id: Option<SlotId>,
        default_cols: usize,
        default_rows: usize,
    ) -> Result<()> {
        if slot_id.is_none() && self.slots.focus_id().is_none() {
            return Ok(());
        }
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness()?;
        if is_focus {
            let file_len = slot.file_size();
            if file_len == 0 {
                self.cursor_offset = 0;
                slot.cursor_offset = 0;
            } else if self.cursor_offset >= file_len {
                self.cursor_offset = file_len.saturating_sub(1);
                slot.cursor_offset = self.cursor_offset;
            }
        }
        if slot.view.view_size() == 0 || slot.view.needs_viewport_resync() {
            let start = slot.view.viewport_start_offset();
            slot.sync_viewport_to(start, default_cols, default_rows)?;
            if is_focus {
                self.last_render_dims = (default_cols, default_rows);
                self.is_dirty = true;
            }
        }
        Ok(())
    }

    /// Installs any built-in or dynamic plugin transformer as the active engine transformer.
    pub fn set_transformer(&mut self, transformer: Box<dyn ViewTransformer + Send + Sync>) {
        let view_id = transformer.id().to_string();
        match view_id.as_str() {
            TRANSFORMER_ID_HEX_SYMBOL => self.view_mode = ViewMode::Hex,
            TRANSFORMER_ID_PLAIN_TEXT => self.view_mode = ViewMode::PlainText,
            _ => {}
        }
        self.transformer = transformer;
        if let Some(slot) = self.slots.focus_slot_mut() {
            slot.view_mode = self.view_mode;
            slot.view_id = view_id;
        }
        self.is_dirty = true;
    }

    /// Pure state setter for built-in ViewMode.
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        let target_id = match mode {
            ViewMode::Hex => TRANSFORMER_ID_HEX_SYMBOL,
            ViewMode::PlainText => TRANSFORMER_ID_PLAIN_TEXT,
        };
        if self.view_mode == mode && self.transformer.id() == target_id {
            return;
        }
        let transformer: Box<dyn ViewTransformer + Send + Sync> = match mode {
            ViewMode::Hex => Box::new(HexSymbolTransformer::with_width_mode(self.hex_width_mode)),
            ViewMode::PlainText => Box::new(PlainTextTransformer::new()),
        };
        self.set_transformer(transformer);
    }

    /// Single-pass byte formatting for active Focus Slot viewport (prefers covering pins,
    /// guards `Mmap` against external truncation `SIGBUS` before every read).
    fn guard_active_slot_before_read(&mut self) -> bool {
        let Some(slot) = self.slots.focus_slot_mut() else {
            return false;
        };
        let Some(backing) = slot.view.backing_mut() else {
            return true;
        };
        match backing.guard_before_read() {
            Ok(status) => {
                if status != FreshnessStatus::Fresh {
                    slot.stale = backing.is_stale();
                    slot.view.invalidate_read_window();
                    self.is_dirty = true;
                }
                true
            }
            Err(err) => {
                slot.stale = backing.is_stale();
                slot.view.invalidate_read_window();
                self.status = EngineStatus::ErrorBanner(err.to_string());
                false
            }
        }
    }

    fn prepare_focus_viewport(&mut self, cols: usize, rows: usize) -> Option<(u64, u64, usize)> {
        let desired_size = cols.saturating_mul(rows);
        let dims_changed = self.last_render_dims != (cols, rows);
        let (file_len, needs_resync, cur_start, bytes_len) = {
            let slot = self.slots.focus_slot_mut()?;
            let file_len = slot.file_size();
            if file_len == 0 {
                self.cursor_offset = 0;
                slot.cursor_offset = 0;
            } else if self.cursor_offset >= file_len {
                self.cursor_offset = file_len.saturating_sub(1);
                slot.cursor_offset = self.cursor_offset;
                self.is_dirty = true;
            }
            let cur_start = slot.view.viewport_start_offset();
            let resync = dims_changed
                || slot.view.view_size() != desired_size
                || slot.view.needs_viewport_resync()
                || cur_start > file_len
                || (file_len == 0 && cur_start != 0);
            (file_len, resync, cur_start, slot.active_viewport_bytes().len())
        };
        if !needs_resync {
            return Some((cur_start, file_len, bytes_len));
        }
        let target_start = self.compute_visible_resync_start(cur_start, cols, rows, desired_size);
        let slot = self.slots.focus_slot_mut()?;
        if let Err(err) = slot.sync_viewport_to(target_start, cols, rows) {
            self.status = EngineStatus::ErrorBanner(err.to_string());
            return None;
        }
        self.last_render_dims = (cols, rows);
        self.is_dirty = true;
        Some((slot.view.viewport_start_offset(), file_len, slot.active_viewport_bytes().len()))
    }

    pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
        let read_ok = self.guard_active_slot_before_read();
        self.invalidate_stale_compare_state();
        if !read_ok {
            self.transformer.set_diff_highlights(&[]);
            let _ = self.transformer.transform_bounded(&[], cols, rows, 0, 0, &[], None);
            return;
        }
        let Some((start_offset, file_len, bytes_len)) = self.prepare_focus_viewport(cols, rows) else {
            return;
        };
        if self.is_dirty || (file_len > 0 && self.transformer.line_count() == 0) {
            self.sync_diff_highlights_for_viewport(start_offset, bytes_len);
            if let Some(slot) = self.slots.focus_slot_ref() {
                let bytes = slot.active_viewport_bytes();
                let source = self
                    .transformer
                    .wants_byte_source()
                    .then(|| slot.read_handle());
                if let Err(e) = self.transformer.transform_bounded_with_source(
                    bytes,
                    cols,
                    rows,
                    start_offset,
                    self.cursor_offset,
                    &self.grep_state.matches,
                    self.grep_state.active_match_index,
                    source.as_ref(),
                ) {
                    self.status = EngineStatus::ErrorBanner(e.to_string());
                }
            }
            self.is_dirty = false;
        }
    }

    /// TUI row slice lookup proxy
    pub fn active_pane_line(&self, pane_idx: usize, line_idx: usize) -> Option<&str> {
        self.transformer.get_pane_line(pane_idx, line_idx)
    }

    /// MCP TOON stream lookup proxy
    pub fn active_agent_representation(&self) -> &str {
        self.transformer.get_agent_representation()
    }

    pub fn cancel_and_join_search(&mut self) {
        if let Some(ref token) = self.grep_state.cancel_token {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(handle) = self.grep_thread.take() {
            let _ = handle.join();
        }
        self.grep_state.is_searching = false;
        self.grep_state.cancel_token = None;
        self.grep_receiver = None;
        self.pending_search_record_history = false;
        if matches!(self.status, EngineStatus::Searching { .. }) {
            self.status = EngineStatus::Ready;
        }
    }

    pub fn start_search(
        &mut self,
        query: String,
        offset: u64,
        match_limit: usize,
        chunk_size: usize,
    ) -> Result<()> {
        self.start_search_with_history(query, offset, match_limit, chunk_size, true)
    }

    pub fn start_search_with_history(
        &mut self,
        query: String,
        offset: u64,
        match_limit: usize,
        chunk_size: usize,
        record_history: bool,
    ) -> Result<()> {
        self.cancel_and_join_search();

        let slot = self.slots.focus_slot_ref().ok_or(Error::NoFileDataLoaded)?;
        let file_path = slot.path.clone();
        let read_handle = slot.read_handle();

        let cancel_token = Arc::new(AtomicBool::new(false));
        self.grep_state.cancel_token = Some(cancel_token.clone());
        self.grep_state.query = query.clone();
        self.grep_state.is_searching = true;
        self.grep_state.error = None;
        self.pending_search_record_history = record_history;
        self.status = EngineStatus::Searching {
            query: query.clone(),
        };

        let (tx, rx) = std::sync::mpsc::channel();
        self.grep_receiver = Some(rx);

        let handle = GrepSearchEngine::search_backing_async(
            file_path,
            query,
            offset,
            match_limit,
            tx,
            cancel_token,
            read_handle,
            chunk_size,
        );

        self.grep_thread = Some(handle);
        Ok(())
    }

    pub fn poll_search_results(&mut self) -> bool {
        let outcome = match self.grep_receiver.as_ref() {
            Some(rx) => rx.try_recv(),
            None => return false,
        };
        match outcome {
            Ok(res) => {
                let record_history = self.pending_search_record_history;
                self.pending_search_record_history = false;
                match res {
                    Ok(result) => {
                        if record_history {
                            self.record_grep_result_for_focus(&result);
                        }
                        self.grep_state.matches = result.matches;
                        self.grep_state.active_match_index = result.active_match_index;
                        self.grep_state.has_more_forward = result.has_more_forward;
                        self.grep_state.has_more_backward = result.has_more_backward;
                        self.grep_state.is_searching = false;
                        self.status = EngineStatus::Ready;
                    }
                    Err(e) => {
                        self.grep_state.error = Some(e.to_string());
                        self.grep_state.is_searching = false;
                        self.status = EngineStatus::ErrorBanner(e.to_string());
                    }
                }
                self.grep_receiver = None;
                if let Some(handle) = self.grep_thread.take() {
                    let _ = handle.join();
                }
                self.grep_state.cancel_token = None;
                self.is_dirty = true;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.grep_receiver = None;
                self.pending_search_record_history = false;
                if let Some(handle) = self.grep_thread.take() {
                    let _ = handle.join();
                }
                self.grep_state.is_searching = false;
                self.grep_state.cancel_token = None;
                let msg = "Search worker terminated unexpectedly".to_string();
                self.grep_state.error = Some(msg.clone());
                self.status = EngineStatus::ErrorBanner(msg);
                self.is_dirty = true;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
        }
    }

    /// Executes a bounded synchronous search over `GrepSearchEngine`, updating `grep_state`
    /// highlights and joining the worker thread before returning.
    pub fn search_sync(
        &mut self,
        query: String,
        start_offset: u64,
        match_limit: usize,
        chunk_size: usize,
    ) -> Result<GrepSearchResult> {
        self.start_search(query, start_offset, match_limit, chunk_size)?;
        let receiver = self
            .grep_receiver
            .take()
            .ok_or_else(|| Error::InvalidOperation("Search receiver missing".into()))?;
        let recv_res = receiver
            .recv()
            .map_err(|_| Error::InvalidOperation("Search worker terminated unexpectedly".into()))?;
        if let Some(handle) = self.grep_thread.take() {
            let _ = handle.join();
        }
        self.grep_state.is_searching = false;
        self.grep_state.cancel_token = None;
        self.pending_search_record_history = false;
        self.is_dirty = true;

        match recv_res {
            Ok(result) => {
                self.record_grep_result_for_focus(&result);
                self.grep_state.matches = result.matches.clone();
                self.grep_state.active_match_index = result.active_match_index;
                self.grep_state.has_more_forward = result.has_more_forward;
                self.grep_state.has_more_backward = result.has_more_backward;
                self.status = EngineStatus::Ready;
                Ok(result)
            }
            Err(err) => {
                self.grep_state.error = Some(err.to_string());
                self.status = EngineStatus::ErrorBanner(err.to_string());
                Err(err)
            }
        }
    }

    /// Runs a bounded synchronous search scoped to either the Focus Slot or an Ambient Slot.
    pub fn search_slot_sync(
        &mut self,
        slot_id: Option<SlotId>,
        query: String,
        start_offset: u64,
        match_limit: usize,
        chunk_size: usize,
    ) -> Result<GrepSearchResult> {
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if is_focus {
            if let Some(slot) = self.slots.focus_slot_mut() {
                let _ = slot.check_freshness();
            }
            return self.search_sync(query, start_offset, match_limit, chunk_size);
        }

        let (file_path, read_handle) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            (slot.path.clone(), slot.read_handle())
        };

        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));
        let handle = GrepSearchEngine::search_backing_async(
            file_path,
            query.clone(),
            start_offset,
            match_limit,
            tx,
            cancel_token,
            read_handle,
            chunk_size,
        );
        let recv_res = rx
            .recv()
            .map_err(|_| Error::InvalidOperation("Search worker terminated unexpectedly".into()))?;
        let _ = handle.join();

        let result = recv_res?;
        if let Ok(slot) = self.slots.resolve_target_mut(slot_id) {
            let sid = slot.id;
            slot.grep_state.query = query;
            slot.grep_state.matches = result.matches.clone();
            slot.grep_state.active_match_index = result.active_match_index;
            slot.grep_state.has_more_forward = result.has_more_forward;
            slot.grep_state.has_more_backward = result.has_more_backward;
            slot.grep_state.error = None;
            self.record_grep_result_for_slot(sid, &result);
        }
        Ok(result)
    }


    pub fn handle_signal(
        &mut self,
        signal: EngineSignal,
        cols: usize,
        rows: usize,
    ) -> Result<()> {
        match signal {
            EngineSignal::Quit => self.cancel_and_join_search(),
            EngineSignal::MarkDirty => self.is_dirty = true,
            EngineSignal::LoadFile(path) => self.open_file(path)?,
            EngineSignal::LoadFileAtOffset(path, offset) => self.open_file_at_offset(path, offset)?,
            EngineSignal::ToggleViewMode => {
                let next_mode = self.view_mode.next();
                self.set_view_mode(next_mode);
            }
            EngineSignal::SetViewMode(mode) => self.set_view_mode(mode),
            EngineSignal::RequestSlide {
                row_delta,
                byte_delta,
            } => {
                self.handle_slide_signal(row_delta, byte_delta, cols, rows)?;
            }
            EngineSignal::JumpToOffset(target_offset) => {
                self.handle_jump_signal(target_offset, cols, rows)?;
            }
            EngineSignal::JumpToBufferTop => {
                if let Some(fv) = self.active_view() {
                    let (target, _) = fv.resident_window_range();
                    self.handle_signal(EngineSignal::JumpToOffset(target), cols, rows)?;
                }
            }
            EngineSignal::JumpToBufferBottom => {
                if let Some(fv) = self.active_view() {
                    let (_, end) = fv.resident_window_range();
                    let target = end.saturating_sub(1);
                    self.handle_signal(EngineSignal::JumpToOffset(target), cols, rows)?;
                }
            }
            _ => self.handle_search_signal(signal)?,
        }
        Ok(())
    }

    fn handle_slide_signal(
        &mut self,
        row_delta: i64,
        byte_delta: i64,
        cols: usize,
        rows: usize,
    ) -> Result<()> {
        let allow_reload = !self.grep_state.is_searching;
        let Some(slot) = self.slots.focus_slot_mut() else {
            return Ok(());
        };
        if cols > 0 && rows > 0 && slot.view.view_size() != cols.saturating_mul(rows) {
            let start = slot.view.viewport_start_offset();
            slot.sync_viewport_to(start, cols, rows)?;
        }
        let max_cursor = slot.file_size().saturating_sub(1);
        let max_start = slot.file_size().saturating_sub(slot.view.view_size() as u64);
        let slide_bytes = row_delta.saturating_mul(cols as i64);
        let cur_start = slot.view.viewport_start_offset();
        let raw_target = if slide_bytes >= 0 {
            cur_start.saturating_add(slide_bytes as u64)
        } else {
            cur_start.saturating_sub(slide_bytes.unsigned_abs())
        };
        let target_start = raw_target.min(max_start);

        let slid = if target_start != cur_start
            && slot
                .find_pinned_slice(target_start, slot.view.view_size())
                .is_some()
        {
            slot.sync_viewport_to(target_start, cols, rows)?;
            true
        } else {
            slot.view.slide_view_by_bytes(slide_bytes, allow_reload)?
        };

        if slid {
            if byte_delta >= 0 {
                self.cursor_offset = self
                    .cursor_offset
                    .saturating_add(byte_delta as u64)
                    .min(max_cursor);
            } else {
                self.cursor_offset = self
                    .cursor_offset
                    .saturating_sub(byte_delta.unsigned_abs());
            }
            slot.cursor_offset = self.cursor_offset;
            self.is_dirty = true;
        }
        Ok(())
    }

    fn handle_jump_signal(&mut self, target_offset: u64, cols: usize, rows: usize) -> Result<()> {
        let Some(slot) = self.slots.focus_slot_mut() else {
            return Ok(());
        };
        if cols > 0 && rows > 0 && slot.view.view_size() != cols.saturating_mul(rows) {
            let start = slot.view.viewport_start_offset();
            slot.sync_viewport_to(start, cols, rows)?;
        }
        let file_len = slot.file_size();
        if file_len == 0 {
            self.cursor_offset = 0;
            slot.cursor_offset = 0;
            return Ok(());
        }

        let clamped_target = target_offset.min(file_len.saturating_sub(1));
        let current_abs_start = slot.view.viewport_start_offset();
        let current_abs_end = slot.view.viewport_end_offset();

        if clamped_target >= current_abs_start && clamped_target < current_abs_end {
            self.cursor_offset = clamped_target;
        } else {
            let target_view_start = self.transformer.align_to_row_start(clamped_target, cols);
            slot.sync_viewport_to(target_view_start, cols, rows)?;
            self.cursor_offset = clamped_target;
        }
        slot.cursor_offset = self.cursor_offset;
        self.is_dirty = true;
        Ok(())
    }

    fn handle_search_signal(&mut self, signal: EngineSignal) -> Result<()> {
        if signal == EngineSignal::CancelSearch {
            self.cancel_and_join_search();
        }
        Ok(())
    }
}
