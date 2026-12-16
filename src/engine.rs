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
    ViewMode, DEFAULT_MAX_OPEN_SLOTS, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::search::{GrepSearchEngine, GrepSearchResult, GrepSearchState, QueryMode};
use crate::slots::{OpenSlotResult, SlotId, SlotManager};
use crate::transformer::ViewTransformer;
use crate::{Error, Result};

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

pub struct FileEngine {
    pub workspace_root: PathBuf,
    canonical_workspace_root: Option<PathBuf>,
    pub enforce_workspace_boundary: bool,
    pub slots: SlotManager,
    pub retained_capacity: usize,
    pub backing_config: BackingConfig,

    pub view_mode: ViewMode,
    pub transformer: Box<dyn ViewTransformer + Send + Sync>,
    pub cursor_offset: u64,
    last_render_dims: (usize, usize),
    pub is_dirty: bool,
    pub status: EngineStatus,

    // Search Subsystem
    pub grep_state: GrepSearchState,
    pub grep_receiver: Option<Receiver<Result<GrepSearchResult>>>,
    pub grep_thread: Option<JoinHandle<()>>,

    // Scanners
    pub shared_picker: fff_search::SharedFilePicker,
    pub shared_frecency: fff_search::SharedFrecency,
}

impl Drop for FileEngine {
    fn drop(&mut self) {
        self.cancel_and_join_search();
    }
}

impl FileEngine {
    pub fn new(workspace_root: PathBuf, retained_capacity: usize) -> Self {
        let canonical_workspace_root = std::fs::canonicalize(&workspace_root).ok();
        let opts = fff_search::FilePickerOptions {
            base_path: workspace_root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let shared_picker = fff_search::SharedFilePicker::default();
        let shared_frecency = fff_search::SharedFrecency::default();
        if let Ok(mut picker_guard) = shared_picker.write() {
            *picker_guard = fff_search::FilePicker::new(opts).ok();
        }
        let _ = shared_picker.trigger_full_rescan_async(&shared_frecency);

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
            transformer: Box::new(HexSymbolTransformer::new()),
            cursor_offset: 0,
            last_render_dims: (0, 0),
            is_dirty: true,
            status: EngineStatus::Ready,
            grep_state: GrepSearchState::default(),
            grep_receiver: None,
            grep_thread: None,
            shared_picker,
            shared_frecency,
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
            Box::new(HexSymbolTransformer::new());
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
            ViewMode::Hex => Box::new(HexSymbolTransformer::new()),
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
            .is_some_and(|slot| slot.path == canonical_path);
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
        Ok(result)
    }

    /// Promotes `slot_id` to the active Focus Slot, losslessly saving the outgoing slot.
    pub fn focus_slot(&mut self, slot_id: SlotId) -> Result<()> {
        if self.slots.focus_id() == Some(slot_id) {
            if let Some(slot) = self.slots.focus_slot_mut() {
                let _ = slot.check_freshness();
                self.cursor_offset = slot.cursor_offset;
            }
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
        Ok(next_focus)
    }

    /// Navigates the Focus Slot or an Ambient Slot to `target_offset` without disturbing Focus.
    pub fn navigate_slot_offset(
        &mut self,
        slot_id: Option<SlotId>,
        target_offset: u64,
        cols: usize,
        rows: usize,
    ) -> Result<(u64, u64, bool)> {
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if is_focus {
            let slot = self.slots.focus_slot_mut().ok_or(Error::NoFileDataLoaded)?;
            let _ = slot.check_freshness();
            let file_len = slot.file_size();
            self.handle_jump_signal(target_offset, cols, rows)?;
            if let Some(focus_slot) = self.slots.focus_slot_mut() {
                focus_slot.cursor_offset = self.cursor_offset;
            }
            return Ok((self.cursor_offset, file_len, self.cursor_offset != target_offset));
        }

        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let file_len = slot.file_size();
        let clamped = if file_len > 0 {
            target_offset.min(file_len.saturating_sub(1))
        } else {
            0
        };
        let aligned = slot
            .ensure_transformer()
            .align_to_row_start(clamped, cols);
        slot.sync_viewport_to(aligned, cols, rows)?;
        slot.cursor_offset = clamped;
        Ok((clamped, file_len, clamped != target_offset))
    }

    /// Renders a TOON viewport for either the Focus Slot or an Ambient Slot in isolation.
    pub fn render_slot_agent_view(
        &mut self,
        slot_id: Option<SlotId>,
        cols: usize,
        rows: usize,
    ) -> Result<(String, String, bool)> {
        let is_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if is_focus {
            let stale = {
                let slot = self.slots.focus_slot_mut().ok_or(Error::NoFileDataLoaded)?;
                let _ = slot.check_freshness();
                slot.stale
            };
            self.transform_active_view(cols, rows);
            return Ok((
                self.transformer.id().to_string(),
                self.active_agent_representation().to_string(),
                stale,
            ));
        }

        let slot = self.slots.resolve_target_mut(slot_id)?;
        let _ = slot.check_freshness();
        let stale = slot.stale;
        let view_id = slot.view_id.clone();
        let body = slot.transform_ambient_view(cols, rows)?.to_string();
        Ok((view_id, body, stale))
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
            ViewMode::Hex => Box::new(HexSymbolTransformer::new()),
            ViewMode::PlainText => Box::new(PlainTextTransformer::new()),
        };
        self.set_transformer(transformer);
    }

    /// Single-pass byte formatting for active Focus Slot viewport (prefers covering pins,
    /// guards `Mmap` against external truncation `SIGBUS` before every read).
    pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
        let Some(slot) = self.slots.focus_slot_mut() else {
            return;
        };
        if let Some(backing) = slot.view.backing_mut() {
            match backing.guard_before_read() {
                Ok(status) => {
                    if status != FreshnessStatus::Fresh {
                        slot.stale = backing.is_stale();
                        slot.view.invalidate_read_window();
                        self.is_dirty = true;
                    }
                }
                Err(err) => {
                    self.status = EngineStatus::ErrorBanner(err.to_string());
                    return;
                }
            }
        }
        let file_len = slot.file_size();
        if file_len == 0 {
            self.cursor_offset = 0;
            slot.cursor_offset = 0;
        } else if self.cursor_offset >= file_len {
            self.cursor_offset = file_len.saturating_sub(1);
            slot.cursor_offset = self.cursor_offset;
            self.is_dirty = true;
        }

        let desired_size = cols.saturating_mul(rows);
        let dims_changed = self.last_render_dims != (cols, rows);
        if dims_changed
            || slot.view.view_size() != desired_size
            || slot.view.needs_viewport_resync()
        {
            let start = slot.view.viewport_start_offset();
            if let Err(err) = slot.sync_viewport_to(start, cols, rows) {
                self.status = EngineStatus::ErrorBanner(err.to_string());
                return;
            }
            self.last_render_dims = (cols, rows);
            self.is_dirty = true;
        }
        let start_offset = slot.view.viewport_start_offset();
        if self.is_dirty || self.transformer.line_count() == 0 {
            let bytes = slot.active_viewport_bytes();
            if let Err(e) = self.transformer.transform(
                bytes,
                cols,
                start_offset,
                self.cursor_offset,
                &self.grep_state.matches,
                self.grep_state.active_match_index,
            ) {
                self.status = EngineStatus::ErrorBanner(e.to_string());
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
        self.cancel_and_join_search();

        let slot = self.slots.focus_slot_ref().ok_or(Error::NoFileDataLoaded)?;
        let file_path = slot.path.clone();
        let read_handle = slot.read_handle();

        let cancel_token = Arc::new(AtomicBool::new(false));
        self.grep_state.cancel_token = Some(cancel_token.clone());
        self.grep_state.query = query.clone();
        self.grep_state.is_searching = true;
        self.grep_state.error = None;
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
                match res {
                    Ok(result) => {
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
        self.is_dirty = true;

        match recv_res {
            Ok(result) => {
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
            slot.grep_state.query = query;
            slot.grep_state.matches = result.matches.clone();
            slot.grep_state.active_match_index = result.active_match_index;
            slot.grep_state.has_more_forward = result.has_more_forward;
            slot.grep_state.has_more_backward = result.has_more_backward;
            slot.grep_state.error = None;
        }
        Ok(result)
    }

    /// Runs a resumable directional streaming SIMD search over the Focus Slot or an
    /// Ambient Slot, storing discovered matches on that slot and supporting live
    /// cancellation and per-chunk progress notifications.
    #[allow(clippy::too_many_arguments)]
    pub fn stream_search_slot(
        &mut self,
        slot_id: Option<SlotId>,
        query: &str,
        query_mode: QueryMode,
        start_offset: u64,
        direction: crate::search_stream::SearchDirection,
        budget: crate::search_stream::SearchBudget,
        cancel_token: &Arc<AtomicBool>,
        on_progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<crate::search_stream::StreamSearchResult> {
        let targets_focus = slot_id.is_none() || slot_id == self.slots.focus_id();
        if targets_focus {
            self.cancel_and_join_search();
        }
        let (resolved_id, file_path, mut read_handle) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            (slot.id, slot.path.clone(), slot.read_handle())
        };

        let result = crate::search_stream::stream_search_with_mode(
            &mut read_handle,
            &file_path,
            query,
            query_mode,
            start_offset,
            direction,
            budget,
            cancel_token,
            on_progress,
        )?;

        let active_idx = if result.matches.is_empty() {
            None
        } else if direction == crate::search_stream::SearchDirection::Backward {
            Some(result.matches.len() - 1)
        } else {
            Some(0)
        };
        let more_fwd = direction == crate::search_stream::SearchDirection::Forward && !result.done;
        let more_bwd = direction == crate::search_stream::SearchDirection::Backward && !result.done;
        let target_state = if Some(resolved_id) == self.slots.focus_id() {
            self.is_dirty = true;
            Some(&mut self.grep_state)
        } else {
            self.slots
                .resolve_target_mut(Some(resolved_id))
                .ok()
                .map(|s| &mut s.grep_state)
        };
        if let Some(gs) = target_state {
            gs.query = query.to_string();
            gs.matches = result.matches.clone();
            gs.active_match_index = active_idx;
            gs.has_more_forward = more_fwd;
            gs.has_more_backward = more_bwd;
            gs.error = None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn create_test_file(name: &str, content: &[u8]) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(name);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(content).unwrap();
        std::fs::canonicalize(&path).unwrap()
    }

    #[test]
    fn test_file_engine_creation_and_open() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_file.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert!(engine.active_view().is_none());

        engine.open_file(&path).unwrap();
        assert!(engine.active_view().is_some());
        assert_eq!(engine.active_path(), Some(path.as_path()));
        assert_eq!(engine.cursor_offset, 0);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_idempotent_set_view_mode() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);

        assert_eq!(engine.view_mode, ViewMode::Hex);
        engine.is_dirty = false;

        // Same mode -> no-op
        engine.set_view_mode(ViewMode::Hex);
        assert!(!engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::Hex);

        // Change mode -> updates view_mode and transformer, marks dirty
        engine.set_view_mode(ViewMode::PlainText);
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::PlainText);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_PLAIN_TEXT);
    }

    #[test]
    fn test_set_transformer_unified_dispatch() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);
        engine.is_dirty = false;

        engine.set_transformer(Box::new(PlainTextTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::PlainText);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_PLAIN_TEXT);

        engine.is_dirty = false;
        engine.set_transformer(Box::new(HexSymbolTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert_eq!(engine.transformer.id(), TRANSFORMER_ID_HEX_SYMBOL);
    }

    #[test]
    fn test_transform_and_proxies() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_transform.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine.transform_active_view(16, 4);
        assert!(!engine.is_dirty);

        let addr_line = engine.active_pane_line(0, 0);
        assert!(addr_line.is_some());

        let hex_line = engine.active_pane_line(1, 0);
        assert!(hex_line.is_some());

        let agent_repr = engine.active_agent_representation();
        assert!(agent_repr.contains("address\thex\tsymbol"));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_handle_signal_slide_and_jump() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_signal.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(16), 16, 2)
            .unwrap();
        assert_eq!(engine.cursor_offset, 16);

        engine
            .handle_signal(
                EngineSignal::RequestSlide {
                    row_delta: 1,
                    byte_delta: 16,
                },
                16,
                2,
            )
            .unwrap();
        assert_eq!(engine.cursor_offset, 32);

        engine
            .handle_signal(EngineSignal::ToggleViewMode, 16, 2)
            .unwrap();
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_jump_to_bottom_viewport_clamping() {
        let root = std::env::temp_dir();
        let content = vec![b'A'; 200];
        let path = create_test_file("engine_test_jump_bottom.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(u64::MAX), 16, 4)
            .unwrap();

        let fv = engine.active_view().unwrap();
        let view_start = fv.viewport_start_offset();

        assert_eq!(view_start, 136);
        assert_eq!(engine.cursor_offset, 199);

        engine.transform_active_view(16, 4);
        assert_eq!(engine.transformer.line_count(), 4);
        for row in 0..4 {
            assert!(engine.active_pane_line(0, row).is_some());
            assert!(engine.active_pane_line(1, row).is_some());
            assert!(engine.active_pane_line(2, row).is_some());
        }

        let _ = std::fs::remove_file(path);
    }

}
