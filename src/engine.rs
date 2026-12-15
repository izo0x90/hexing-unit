use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::backing::{BackingConfig, FileBacking};
use crate::buffered_file::{
    BufferedFileView, HexSymbolTransformer, PlainTextTransformer,
};
use crate::config::ViewMode;
use crate::search::{GrepSearchEngine, GrepSearchResult, GrepSearchState};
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
    pub file_view: Option<BufferedFileView>,
    pub file_path: Option<PathBuf>,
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

        Self {
            workspace_root,
            enforce_workspace_boundary: true,
            file_view: None,
            file_path: None,
            retained_capacity,
            backing_config: BackingConfig {
                max_memory_bytes: (retained_capacity > 0).then_some(retained_capacity as u64),
                ..BackingConfig::default()
            },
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
        self.backing_config = config;
    }

    pub fn validate_path_within_workspace(&self, path: &Path) -> Result<PathBuf> {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        };
        if !self.enforce_workspace_boundary {
            return Ok(candidate);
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
        self.open_file_at_offset(path, 0)
    }

    pub fn open_file_at_offset<P: AsRef<Path>>(&mut self, path: P, offset: u64) -> Result<()> {
        let path_buf = self.validate_path_within_workspace(path.as_ref())?;
        self.cancel_and_join_search();

        let backing = FileBacking::open(&path_buf, &self.backing_config)?;
        let file_size = backing.file_size();
        let clamped_offset = if file_size > 0 {
            offset.min(file_size.saturating_sub(1))
        } else {
            0
        };
        let file_view = BufferedFileView::from_backing(backing, 0, clamped_offset)?;

        self.file_view = Some(file_view);
        self.file_path = Some(path_buf);
        self.cursor_offset = clamped_offset;
        self.is_dirty = true;
        self.status = EngineStatus::Ready;
        Ok(())
    }

    /// Installs any built-in or dynamic plugin transformer as the active engine transformer.
    pub fn set_transformer(&mut self, transformer: Box<dyn ViewTransformer + Send + Sync>) {
        match transformer.id() {
            crate::config::TRANSFORMER_ID_HEX_SYMBOL => self.view_mode = ViewMode::Hex,
            crate::config::TRANSFORMER_ID_PLAIN_TEXT => self.view_mode = ViewMode::PlainText,
            _ => {}
        }
        self.transformer = transformer;
        self.is_dirty = true;
    }

    /// Pure state setter for built-in ViewMode.
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        let target_id = match mode {
            ViewMode::Hex => crate::config::TRANSFORMER_ID_HEX_SYMBOL,
            ViewMode::PlainText => crate::config::TRANSFORMER_ID_PLAIN_TEXT,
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

    /// Single-pass byte formatting for active viewport
    pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
        if let Some(ref mut fv) = self.file_view {
            fv.resize(cols, rows);
            let start_offset = fv.viewport_start_offset();
            if self.is_dirty || self.transformer.line_count() == 0 {
                let bytes = fv.active_bytes();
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

        let (file_path, buffer_data, buffer_start_offset, buffer_size) = match self.file_view {
            Some(ref fv) => {
                let fp = match self.file_path {
                    Some(ref p) => p.clone(),
                    None => return Err(Error::NoFileDataLoaded),
                };
                (
                    fp,
                    fv.shared_buffer(),
                    fv.buffer_offset(),
                    fv.buffer_loaded_size(),
                )
            }
            None => return Err(Error::NoFileDataLoaded),
        };

        let cancel_token = Arc::new(AtomicBool::new(false));
        self.grep_state.cancel_token = Some(cancel_token.clone());
        self.grep_state.query = query.clone();
        self.grep_state.is_searching = true;
        self.grep_state.error = None;
        self.status = EngineStatus::Searching { query: query.clone() };

        let (tx, rx) = std::sync::mpsc::channel();
        self.grep_receiver = Some(rx);

        let handle = GrepSearchEngine::search_file(
            file_path,
            query,
            offset,
            match_limit,
            tx,
            cancel_token,
            buffer_data,
            buffer_start_offset,
            buffer_size,
            chunk_size,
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
                if let Some(ref fv) = self.file_view {
                    let target = fv.buffer_offset();
                    self.handle_signal(EngineSignal::JumpToOffset(target), cols, rows)?;
                }
            }
            EngineSignal::JumpToBufferBottom => {
                if let Some(ref fv) = self.file_view {
                    let end = fv.buffer_offset() + fv.buffer_loaded_size() as u64;
                    let target = end.saturating_sub(1);
                    self.handle_signal(EngineSignal::JumpToOffset(target), cols, rows)?;
                }
            }
            _ => self.handle_search_signal(signal)?,
        }
        Ok(())
    }

    fn handle_slide_signal(&mut self, row_delta: i64, byte_delta: i64, cols: usize, rows: usize) -> Result<()> {
        let allow_reload = !self.grep_state.is_searching;
        if let Some(ref mut fv) = self.file_view {
            if cols > 0 && rows > 0 {
                fv.resize(cols, rows);
            }
            let max_cursor = fv.file_size().unwrap_or(0).saturating_sub(1);
            let slide_bytes = row_delta.saturating_mul(cols as i64);
            let slid = fv.slide_view_by_bytes(slide_bytes, allow_reload)?;
            if slid {
                if byte_delta >= 0 {
                    self.cursor_offset = self.cursor_offset.saturating_add(byte_delta as u64).min(max_cursor);
                } else {
                    self.cursor_offset = self.cursor_offset.saturating_sub(byte_delta.unsigned_abs());
                }
                self.is_dirty = true;
            }
        }
        Ok(())
    }

    fn handle_jump_signal(&mut self, target_offset: u64, cols: usize, rows: usize) -> Result<()> {
        if let Some(ref mut fv) = self.file_view {
            if cols > 0 && rows > 0 {
                fv.resize(cols, rows);
            }
            let file_len = fv.file_size().unwrap_or(0);
            if file_len == 0 {
                self.cursor_offset = 0;
                return Ok(());
            }

            let clamped_target = target_offset.min(file_len.saturating_sub(1));
            let current_abs_start = fv.viewport_start_offset();
            let current_abs_end = fv.viewport_end_offset();

            if clamped_target >= current_abs_start && clamped_target < current_abs_end {
                self.cursor_offset = clamped_target;
            } else {
                let target_view_start = self.transformer.align_to_row_start(clamped_target, cols);
                fv.set_viewport_start(target_view_start)?;
                self.cursor_offset = clamped_target;
            }
            self.is_dirty = true;
        }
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
        path
    }

    #[test]
    fn test_file_engine_creation_and_open() {
        let root = std::env::temp_dir();
        let content = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let path = create_test_file("engine_test_file.txt", content);

        let mut engine = FileEngine::new(root, 1024);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert!(engine.file_view.is_none());

        engine.open_file(&path).unwrap();
        assert!(engine.file_view.is_some());
        assert_eq!(engine.file_path, Some(path.clone()));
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
        assert_eq!(engine.transformer.id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);
    }

    #[test]
    fn test_set_transformer_unified_dispatch() {
        let root = std::env::temp_dir();
        let mut engine = FileEngine::new(root, 1024);
        engine.is_dirty = false;

        engine.set_transformer(Box::new(PlainTextTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::PlainText);
        assert_eq!(engine.transformer.id(), crate::config::TRANSFORMER_ID_PLAIN_TEXT);

        engine.is_dirty = false;
        engine.set_transformer(Box::new(HexSymbolTransformer::new()));
        assert!(engine.is_dirty);
        assert_eq!(engine.view_mode, ViewMode::Hex);
        assert_eq!(engine.transformer.id(), crate::config::TRANSFORMER_ID_HEX_SYMBOL);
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

        // Jump to offset 16
        engine
            .handle_signal(EngineSignal::JumpToOffset(16), 16, 2)
            .unwrap();
        assert_eq!(engine.cursor_offset, 16);

        // Slide view forward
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

        // Toggle view mode signal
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

        // Wait or poll
        if let Some(handle) = engine.grep_thread.take() {
            let _ = handle.join();
        }
        let received = engine.poll_search_results();
        assert!(received);
        assert_eq!(engine.grep_state.matches.len(), 3);

        // Test cancel
        engine.cancel_and_join_search();
        assert!(!engine.grep_state.is_searching);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_jump_to_bottom_viewport_clamping() {
        let root = std::env::temp_dir();
        // 200 bytes content
        let content = vec![b'A'; 200];
        let path = create_test_file("engine_test_jump_bottom.txt", &content);

        let mut engine = FileEngine::new(root, 1024);
        engine.open_file(&path).unwrap();

        // Viewport: 16 cols x 4 rows = 64 bytes
        engine
            .handle_signal(EngineSignal::JumpToOffset(u64::MAX), 16, 4)
            .unwrap();

        let fv = engine.file_view.as_ref().unwrap();
        let view_start = fv.viewport_start_offset();

        // Max start = 200 - 64 = 136
        assert_eq!(view_start, 136);
        assert_eq!(engine.cursor_offset, 199);

        // Verify active view transformation produces full page (4 rows)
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

        // Initial view_start is 0, visible range 0..64
        engine
            .handle_signal(EngineSignal::JumpToOffset(20), 16, 4)
            .unwrap();

        let fv = engine.file_view.as_ref().unwrap();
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

        let fv = engine.file_view.as_ref().unwrap();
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

        let fv = engine.file_view.as_ref().unwrap();
        assert_eq!(fv.viewport_start_offset(), 10);

        // Execute gg jump to offset 0
        engine
            .handle_signal(EngineSignal::JumpToOffset(0), 16, 4)
            .unwrap();

        let fv = engine.file_view.as_ref().unwrap();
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

        // Jump to last byte
        engine
            .handle_signal(EngineSignal::JumpToOffset(99), 16, 4)
            .unwrap();
        assert_eq!(engine.cursor_offset, 99);

        // Attempt sliding forward past EOF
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

        // Set cursor offset exceeding i64::MAX (9.22 Exabytes)
        let exabyte_offset: u64 = 10_000_000_000_000_000_000;
        engine.cursor_offset = exabyte_offset;

        // Perform forward slide without wrapping to 0
        engine.cursor_offset = engine.cursor_offset.saturating_add(100);
        assert_eq!(engine.cursor_offset, exabyte_offset + 100);

        // Perform backward slide
        engine.cursor_offset = engine.cursor_offset.saturating_sub(50);
        assert_eq!(engine.cursor_offset, exabyte_offset + 50);

        // Test saturating sub at 0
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

        // Outside absolute path and relative `..` traversal must be rejected by default
        assert!(engine.open_file(&outside_file).is_err());
        assert!(engine.open_file(Path::new("../outside/out.bin")).is_err());

        // Opt-in escape hatch disables workspace boundary enforcement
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
}
