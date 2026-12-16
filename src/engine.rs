use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::backing::{BackingConfig, BackingMode};
use crate::buffered_file::{
    BufferedFileView, HexSymbolTransformer, PlainTextTransformer,
};
use crate::config::{
    ViewMode, DEFAULT_MAX_OPEN_SLOTS, TRANSFORMER_ID_HEX_SYMBOL, TRANSFORMER_ID_PLAIN_TEXT,
};
use crate::search::{GrepSearchEngine, GrepSearchResult, GrepSearchState};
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
    pub enforce_workspace_boundary: bool,
    pub slots: SlotManager,
    pub retained_capacity: usize,
    pub backing_config: BackingConfig,

    pub view_mode: ViewMode,
    pub transformer: Box<dyn ViewTransformer + Send + Sync>,
    pub cursor_offset: u64,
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

impl FileEngine {
    pub fn new(workspace_root: PathBuf, retained_capacity: usize) -> Self {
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
        let slots = SlotManager::new(
            DEFAULT_MAX_OPEN_SLOTS,
            backing_config.effective_memory_budget(),
        );

        Self {
            workspace_root,
            enforce_workspace_boundary: true,
            slots,
            retained_capacity,
            backing_config,
            view_mode: ViewMode::Hex,
            transformer: Box::new(HexSymbolTransformer::new()),
            cursor_offset: 0,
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
        self.backing_config = config;
        self.slots.set_memory_budget(budget);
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

    /// Mirrors Focus Slot metadata (cursor, view mode/id, grep state) without removing `self.transformer`.
    pub fn sync_focus_slot_metadata(&mut self) {
        let cursor = self.cursor_offset;
        let view_mode = self.view_mode;
        let view_id = self.transformer.id().to_string();
        let grep_clone = self.grep_state.clone();
        if let Some(slot) = self.slots.focus_slot_mut() {
            slot.cursor_offset = cursor;
            slot.view_mode = view_mode;
            slot.view_id = view_id;
            slot.grep_state = grep_clone;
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
        let canonical_root = std::fs::canonicalize(&self.workspace_root)?;
        let canonical_target = std::fs::canonicalize(&candidate)?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(Error::InvalidOperation(format!(
                "Path '{}' escapes workspace root '{}'",
                path.display(),
                canonical_root.display()
            )));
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
        let will_switch_focus = focus || prev_focus.is_none();
        if will_switch_focus && prev_focus.is_some() {
            self.cancel_and_join_search();
            self.save_focus_slot_state();
        }

        let result = match self
            .slots
            .open_slot(canonical_path, offset, &effective_config, focus)
        {
            Ok(res) => res,
            Err(err) => {
                if will_switch_focus && prev_focus.is_some() {
                    self.load_focus_slot_state();
                }
                return Err(err);
            }
        };

        if result.focused {
            if prev_focus.is_none() && !result.reused {
                self.cursor_offset = result.cursor_offset;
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

    /// Single-pass byte formatting for active Focus Slot viewport (prefers covering pins).
    pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
        let Some(slot) = self.slots.focus_slot_mut() else {
            return;
        };
        let desired_size = cols.saturating_mul(rows);
        if slot.view.view_size() != desired_size {
            let start = slot.view.viewport_start_offset();
            let _ = slot.sync_viewport_to(start, cols, rows);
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
        let (buffer_data, buffer_start_offset, buffer_size) = slot.search_window(offset, chunk_size);

        let cancel_token = Arc::new(AtomicBool::new(false));
        self.grep_state.cancel_token = Some(cancel_token.clone());
        self.grep_state.query = query.clone();
        self.grep_state.is_searching = true;
        self.grep_state.error = None;
        self.status = EngineStatus::Searching { query: query.clone() };

        let (tx, rx) = std::sync::mpsc::channel();
        self.grep_receiver = Some(rx);

        let handle = GrepSearchEngine::search_file(
            file_path, query, offset, match_limit, tx, cancel_token,
            buffer_data, buffer_start_offset, buffer_size, chunk_size,
        );

        self.grep_thread = Some(handle);
        Ok(())
    }

    pub fn poll_search_results(&mut self) -> bool {
        if let Some(ref rx) = self.grep_receiver {
            if let Ok(res) = rx.try_recv() {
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
                self.grep_thread = None;
                self.grep_state.cancel_token = None;
                self.is_dirty = true;
                return true;
            }
        }
        false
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

        let (file_path, buffer_data, buffer_start_offset, buffer_size) = {
            let slot = self.slots.resolve_target_mut(slot_id)?;
            let _ = slot.check_freshness();
            let (buf, start, len) = slot.search_window(start_offset, chunk_size);
            (slot.path.clone(), buf, start, len)
        };

        let (tx, rx) = std::sync::mpsc::channel();
        let cancel_token = Arc::new(AtomicBool::new(false));
        let handle = GrepSearchEngine::search_file(
            file_path, query.clone(), start_offset, match_limit, tx, cancel_token,
            buffer_data, buffer_start_offset, buffer_size, chunk_size,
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
            EngineSignal::RequestSlide { row_delta, byte_delta } => {
                self.handle_slide_signal(row_delta, byte_delta, cols, rows)?;
            }
            EngineSignal::JumpToOffset(target_offset) => {
                self.handle_jump_signal(target_offset, cols, rows)?;
            }
            EngineSignal::JumpToBufferTop => {
                if let Some(fv) = self.active_view() {
                    let target = fv.buffer_offset();
                    self.handle_signal(EngineSignal::JumpToOffset(target), cols, rows)?;
                }
            }
            EngineSignal::JumpToBufferBottom => {
                if let Some(fv) = self.active_view() {
                    let end = fv.buffer_offset() + fv.buffer_loaded_size() as u64;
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
        let slide_bytes = row_delta.saturating_mul(cols as i64);
        let cur_start = slot.view.viewport_start_offset();
        let target_start = if slide_bytes >= 0 {
            cur_start.saturating_add(slide_bytes as u64)
        } else {
            cur_start.saturating_sub(slide_bytes.unsigned_abs())
        };

        let slid = if slot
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
    fn test_search_and_cancel() {
        let root = std::env::temp_dir();
        let content = b"hello world\nhello rust\nhello hexing\n";
        let path = create_test_file("engine_test_search.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .start_search("hello".to_string(), 0, 10, 1024 * 1024)
            .unwrap();
        assert!(engine.grep_state.is_searching);

        if let Some(handle) = engine.grep_thread.take() {
            let _ = handle.join();
        }
        let received = engine.poll_search_results();
        assert!(received);
        assert_eq!(engine.grep_state.matches.len(), 3);

        engine.cancel_and_join_search();
        assert!(!engine.grep_state.is_searching);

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

    #[test]
    fn test_jump_in_bounds_no_viewport_shift() {
        let root = std::env::temp_dir();
        let content = vec![b'B'; 200];
        let path = create_test_file("engine_test_jump_in_bounds.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(20), 16, 4)
            .unwrap();

        let fv = engine.active_view().unwrap();
        let view_start = fv.viewport_start_offset();

        assert_eq!(view_start, 0);
        assert_eq!(engine.cursor_offset, 20);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_small_file_jump_to_bottom() {
        let root = std::env::temp_dir();
        let content = vec![b'C'; 10];
        let path = create_test_file("engine_test_small_jump.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(u64::MAX), 16, 4)
            .unwrap();

        let fv = engine.active_view().unwrap();
        let view_start = fv.viewport_start_offset();

        assert_eq!(view_start, 0);
        assert_eq!(engine.cursor_offset, 9);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_gg_jump_to_top_unaligned_viewport() {
        let root = std::env::temp_dir();
        let content = vec![b'D'; 200];
        let path = create_test_file("engine_test_gg_unaligned.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file_at_offset(&path, 10).unwrap();

        let fv = engine.active_view().unwrap();
        assert_eq!(fv.viewport_start_offset(), 10);

        engine
            .handle_signal(EngineSignal::JumpToOffset(0), 16, 4)
            .unwrap();

        let fv = engine.active_view().unwrap();
        assert_eq!(fv.viewport_start_offset(), 0);
        assert_eq!(engine.cursor_offset, 0);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_eof_slide_clamping_boundary() {
        let root = std::env::temp_dir();
        let content = vec![b'E'; 100];
        let path = create_test_file("engine_test_eof_clamping.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        engine
            .handle_signal(EngineSignal::JumpToOffset(99), 16, 4)
            .unwrap();
        assert_eq!(engine.cursor_offset, 99);

        engine
            .handle_signal(
                EngineSignal::RequestSlide {
                    row_delta: 1,
                    byte_delta: 1,
                },
                16,
                4,
            )
            .unwrap();

        assert_eq!(engine.cursor_offset, 99);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_engine_status_default_and_transitions() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);

        assert_eq!(EngineStatus::default(), EngineStatus::Ready);
        assert_eq!(engine.status(), &EngineStatus::Ready);

        engine.set_status(EngineStatus::Loading { target_offset: 100 });
        assert_eq!(engine.status(), &EngineStatus::Loading { target_offset: 100 });

        engine.set_status(EngineStatus::Searching { query: "foo".to_string() });
        assert_eq!(engine.status(), &EngineStatus::Searching { query: "foo".to_string() });

        engine.set_status(EngineStatus::ErrorBanner("test error".to_string()));
        assert_eq!(engine.status(), &EngineStatus::ErrorBanner("test error".to_string()));

        engine.set_status(EngineStatus::Ready);
        assert_eq!(engine.status(), &EngineStatus::Ready);
    }

    #[test]
    fn test_exabyte_cursor_offset_arithmetic() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);

        let exabyte_offset: u64 = 10_000_000_000_000_000_000;
        engine.cursor_offset = exabyte_offset;

        engine.cursor_offset = engine.cursor_offset.saturating_add(100);
        assert_eq!(engine.cursor_offset, exabyte_offset + 100);

        engine.cursor_offset = engine.cursor_offset.saturating_sub(50);
        assert_eq!(engine.cursor_offset, exabyte_offset + 50);

        engine.cursor_offset = 10;
        engine.cursor_offset = engine.cursor_offset.saturating_sub(100);
        assert_eq!(engine.cursor_offset, 0);
    }

    #[test]
    fn test_workspace_boundary_allows_inside_and_denies_outside_or_traversal() {
        let base = std::env::temp_dir().join("hexing_ws_boundary_test");
        let inside_dir = base.join("ws");
        let outside_dir = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&inside_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let inside_file = inside_dir.join("in.bin");
        let outside_file = outside_dir.join("out.bin");
        std::fs::write(&inside_file, b"inside").unwrap();
        std::fs::write(&outside_file, b"outside").unwrap();

        let mut engine = FileEngine::new(inside_dir.clone(), 1024);
        assert!(engine.open_file(&inside_file).is_ok());
        assert!(engine.open_file(Path::new("in.bin")).is_ok());

        assert!(engine.open_file(&outside_file).is_err());
        assert!(engine.open_file(Path::new("../outside/out.bin")).is_err());

        engine.set_workspace_boundary_enforcement(false);
        assert!(engine.open_file(&outside_file).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_search_sync_finds_matches_and_updates_grep_state() {
        let content = b"alpha needle beta needle gamma";
        let path = create_test_file("hexing_engine_search_sync.txt", content);
        let mut engine = FileEngine::new(std::env::temp_dir(), 1024);
        engine.open_file(&path).unwrap();

        let res = engine.search_sync("needle".to_string(), 0, 10, 1024).unwrap();
        assert_eq!(res.matches.len(), 2);
        assert_eq!(res.matches[0].start, 6);
        assert_eq!(res.matches[0].end, 12);
        assert_eq!(res.matches[1].start, 18);
        assert_eq!(engine.grep_state.matches.len(), 2);
        assert!(!engine.grep_state.is_searching);
        assert_eq!(engine.status(), &EngineStatus::Ready);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_multi_slot_focus_switch_and_ambient_isolation() {
        let dir = std::env::temp_dir().join("hexing_engine_multislot_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("a.txt");
        let file_b = dir.join("b.txt");
        std::fs::write(&file_a, b"AAAA_ALPHA_AAAA_ALPHA").unwrap();
        std::fs::write(&file_b, b"BBBB_BETA_BBBB_BETA_XYZ").unwrap();

        let mut engine = FileEngine::new(dir.clone(), 64 * 1024);
        let s1 = engine
            .open_slot_with_options(&file_a, Some(5), None, None, true)
            .unwrap();
        engine.set_view_mode(ViewMode::PlainText);

        let s2 = engine
            .open_slot_with_options(&file_b, Some(10), None, None, false)
            .unwrap();
        assert_eq!(engine.slots.focus_id(), Some(s1.slot_id));
        assert_eq!(engine.cursor_offset, 5);
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        // Ambient read & navigate on s2 must NOT alter s1's focus, cursor, or view_mode
        let (nav_cur, _, _) = engine
            .navigate_slot_offset(Some(s2.slot_id), 15, 16, 4)
            .unwrap();
        assert_eq!(nav_cur, 15);
        assert_eq!(engine.cursor_offset, 5);
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        let (amb_view, amb_body, _) = engine
            .render_slot_agent_view(Some(s2.slot_id), 16, 4)
            .unwrap();
        assert_eq!(amb_view, TRANSFORMER_ID_HEX_SYMBOL);
        assert!(amb_body.contains("BETA"));
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        // Switching focus to s2 restores s2's cursor (15) & Hex mode; switching back restores s1
        engine.focus_slot(s2.slot_id).unwrap();
        assert_eq!(engine.cursor_offset, 15);
        assert_eq!(engine.view_mode, ViewMode::Hex);

        engine.focus_slot(s1.slot_id).unwrap();
        assert_eq!(engine.cursor_offset, 5);
        assert_eq!(engine.view_mode, ViewMode::PlainText);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
