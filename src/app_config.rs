use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::{
    DEFAULT_FALLBACK_PAGE_SIZE, DEFAULT_HEAP_SNAPSHOT_THRESHOLD, DEFAULT_MAX_MEMORY_FALLBACK,
    DEFAULT_MCP_COLS, DEFAULT_MCP_DIFF_MAX_RUNS, DEFAULT_MCP_LIST_FILES,
    DEFAULT_MCP_MAX_READ_BYTES, DEFAULT_MCP_READ_BYTES, DEFAULT_MCP_ROWS,
    DEFAULT_MCP_SEARCH_MAX_MATCHES, DEFAULT_STREAM_CHUNK_BYTES, DEFAULT_WORKSPACE_MAX_DEPTH,
    DEFAULT_WORKSPACE_MAX_ENTRIES, HARD_MAX_HEX_WIDTH, HARD_MAX_MCP_READ_BYTES,
    HARD_MAX_WORKSPACE_DEPTH, HARD_MAX_WORKSPACE_ENTRIES, KeyBindings, MAX_MCP_COLS,
    MAX_MCP_DIFF_RUNS, MAX_MCP_ROWS, MAX_MCP_SEARCH_MATCHES, PickerConfig, Theme,
};

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../assets/default_config.toml");

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub struct ConfigError {
    pub message: String,
}

impl ConfigError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// Hex bytes-per-row sizing strategy injected into `HexSymbolTransformer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HexWidthMode {
    /// Snap down to the largest power of 2 (8, 16, 32, ...) fitting the terminal width.
    Pow2,
    /// Fill all available terminal width.
    Auto,
    /// Fixed explicit bytes-per-row (`1..=HARD_MAX_HEX_WIDTH`).
    Fixed(usize),
}

impl Default for HexWidthMode {
    fn default() -> Self {
        Self::Pow2
    }
}

impl HexWidthMode {
    pub fn parse_cli(raw: &str) -> Result<Self, ConfigError> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("pow2") {
            return Ok(Self::Pow2);
        }
        if trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        if let Ok(n) = trimmed.parse::<usize>() {
            if n == 0 || n > HARD_MAX_HEX_WIDTH {
                return Err(ConfigError::new(format!(
                    "hex_width_mode fixed value {} out of range (must be 1..={})",
                    n, HARD_MAX_HEX_WIDTH
                )));
            }
            return Ok(Self::Fixed(n));
        }
        Err(ConfigError::new(format!(
            "invalid hex width mode '{}': expected 'pow2', 'auto', or integer 1..={}",
            trimmed, HARD_MAX_HEX_WIDTH
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TuiConfig {
    pub hex_width_mode: HexWidthMode,
    pub which_key_delay_ms: u64,
    pub key_chord_timeout_ms: u64,
    pub show_welcome_hints: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            hex_width_mode: HexWidthMode::Pow2,
            which_key_delay_ms: 250,
            key_chord_timeout_ms: 500,
            show_welcome_hints: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    pub default_read_bytes: usize,
    pub max_read_bytes: usize,
    pub max_list_files: usize,
    pub workspace_max_depth: usize,
    pub default_search_max_matches: usize,
    pub default_diff_max_diffs: usize,
    pub default_viewport_rows: usize,
    pub default_viewport_cols: usize,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            default_read_bytes: DEFAULT_MCP_READ_BYTES,
            max_read_bytes: DEFAULT_MCP_MAX_READ_BYTES,
            max_list_files: DEFAULT_MCP_LIST_FILES,
            workspace_max_depth: DEFAULT_WORKSPACE_MAX_DEPTH,
            default_search_max_matches: DEFAULT_MCP_SEARCH_MAX_MATCHES,
            default_diff_max_diffs: DEFAULT_MCP_DIFF_MAX_RUNS,
            default_viewport_rows: DEFAULT_MCP_ROWS,
            default_viewport_cols: DEFAULT_MCP_COLS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfig {
    pub auto_discover: bool,
    pub plugin_dirs: Vec<PathBuf>,
    pub disabled_plugins: Vec<String>,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            auto_discover: true,
            plugin_dirs: Vec::new(),
            disabled_plugins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub max_entries: usize,
    pub max_depth: usize,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_WORKSPACE_MAX_ENTRIES,
            max_depth: DEFAULT_WORKSPACE_MAX_DEPTH,
            include_hidden: false,
            respect_gitignore: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackingAppConfig {
    pub mmap_min_bytes: u64,
    pub max_ram_budget_bytes: u64,
}

impl Default for BackingAppConfig {
    fn default() -> Self {
        Self {
            mmap_min_bytes: DEFAULT_HEAP_SNAPSHOT_THRESHOLD,
            max_ram_budget_bytes: DEFAULT_MAX_MEMORY_FALLBACK,
        }
    }
}

/// Top-level single-source-of-truth configuration parsed from embedded
/// `assets/default_config.toml` < user XDG/explicit TOML < CLI overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap_path: Option<PathBuf>,
    pub tui: TuiConfig,
    pub mcp: McpConfig,
    pub plugins: PluginConfig,
    pub workspace: WorkspaceConfig,
    pub backing: BackingAppConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self::from_default_toml().unwrap_or_else(|_| Self {
            theme_path: None,
            keymap_path: None,
            tui: TuiConfig::default(),
            mcp: McpConfig::default(),
            plugins: PluginConfig::default(),
            workspace: WorkspaceConfig::default(),
            backing: BackingAppConfig::default(),
        })
    }
}

/// Partial TOML overlay struct allowing user config files to specify only the
/// keys they want to override while still strictly rejecting unknown keys.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialAppConfig {
    theme_path: Option<PathBuf>,
    keymap_path: Option<PathBuf>,
    tui: Option<PartialTuiConfig>,
    mcp: Option<PartialMcpConfig>,
    plugins: Option<PartialPluginConfig>,
    workspace: Option<PartialWorkspaceConfig>,
    backing: Option<PartialBackingAppConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialTuiConfig {
    hex_width_mode: Option<HexWidthMode>,
    which_key_delay_ms: Option<u64>,
    key_chord_timeout_ms: Option<u64>,
    show_welcome_hints: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialMcpConfig {
    default_read_bytes: Option<usize>,
    max_read_bytes: Option<usize>,
    max_list_files: Option<usize>,
    workspace_max_depth: Option<usize>,
    default_search_max_matches: Option<usize>,
    default_diff_max_diffs: Option<usize>,
    default_viewport_rows: Option<usize>,
    default_viewport_cols: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialPluginConfig {
    auto_discover: Option<bool>,
    plugin_dirs: Option<Vec<PathBuf>>,
    disabled_plugins: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialWorkspaceConfig {
    max_entries: Option<usize>,
    max_depth: Option<usize>,
    include_hidden: Option<bool>,
    respect_gitignore: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialBackingAppConfig {
    mmap_min_bytes: Option<u64>,
    max_ram_budget_bytes: Option<u64>,
}

#[derive(Debug, Default, Clone)]
pub struct CliConfigOverrides {
    pub theme_path: Option<PathBuf>,
    pub keymap_path: Option<PathBuf>,
    pub hex_width_mode: Option<HexWidthMode>,
    pub max_read_bytes: Option<usize>,
    pub extra_plugin_dirs: Vec<PathBuf>,
    pub no_plugins: bool,
    pub max_ram_budget_bytes: Option<u64>,
    pub include_hidden: Option<bool>,
    pub respect_gitignore: Option<bool>,
}

impl AppConfig {
    pub fn from_default_toml() -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(DEFAULT_CONFIG_TOML).map_err(|e| {
            ConfigError::new(format!("embedded default_config.toml parse error: {}", e))
        })?;
        cfg.validate_bounds()?;
        Ok(cfg)
    }

    /// Resolves the default user config path using an injected environment lookup
    /// (`$XDG_CONFIG_HOME/hexing-unit/config.toml` or `$HOME/.config/hexing-unit/config.toml`).
    pub fn default_config_path_with_env(
        env_fn: impl Fn(&str) -> Option<String>,
    ) -> Option<PathBuf> {
        if let Some(xdg) = env_fn("XDG_CONFIG_HOME").filter(|s| !s.trim().is_empty()) {
            return Some(PathBuf::from(xdg).join("hexing-unit").join("config.toml"));
        }
        if let Some(home) = env_fn("HOME").filter(|s| !s.trim().is_empty()) {
            return Some(
                PathBuf::from(home)
                    .join(".config")
                    .join("hexing-unit")
                    .join("config.toml"),
            );
        }
        None
    }

    pub fn default_plugin_dirs_with_env(env_fn: &impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(xdg) = env_fn("XDG_CONFIG_HOME").filter(|s| !s.trim().is_empty()) {
            dirs.push(PathBuf::from(xdg).join("hexing-unit").join("plugins"));
        } else if let Some(home) = env_fn("HOME").filter(|s| !s.trim().is_empty()) {
            dirs.push(
                PathBuf::from(home)
                    .join(".config")
                    .join("hexing-unit")
                    .join("plugins"),
            );
        }
        if let Some(xdg_data) = env_fn("XDG_DATA_HOME").filter(|s| !s.trim().is_empty()) {
            dirs.push(PathBuf::from(xdg_data).join("hexing-unit").join("plugins"));
        } else if let Some(home) = env_fn("HOME").filter(|s| !s.trim().is_empty()) {
            dirs.push(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("hexing-unit")
                    .join("plugins"),
            );
        }
        dirs
    }

    /// Resolves bundled plugin directories relative to the executable path:
    /// 1. `<exe_dir>/plugins` (unpacked release tarball or portable bundle)
    /// 2. `<prefix>/lib/hexing-unit/plugins` (FHS/Homebrew prefix layout where `<exe_dir>` is `<prefix>/bin`)
    pub fn exe_relative_plugin_dirs(exe_path: Option<&Path>) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let Some(exe_dir) = exe_path.and_then(Path::parent) else {
            return dirs;
        };
        if exe_dir.as_os_str().is_empty() {
            return dirs;
        }
        dirs.push(exe_dir.join("plugins"));
        if let Some(prefix) = exe_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            dirs.push(prefix.join("lib").join("hexing-unit").join("plugins"));
        }
        dirs
    }

    /// Resolves all auto-discovered plugin directories in precedence order:
    /// user XDG dirs first, followed by executable-relative bundled dirs.
    pub fn default_plugin_dirs_with_env_and_exe(
        env_fn: &impl Fn(&str) -> Option<String>,
        exe_path: Option<&Path>,
    ) -> Vec<PathBuf> {
        let mut dirs = Self::default_plugin_dirs_with_env(env_fn);
        for dir in Self::exe_relative_plugin_dirs(exe_path) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// Loads effective `AppConfig` by layering:
    /// `embedded default_config.toml < XDG/explicit config file < CLI overrides`.
    ///
    /// Zero direct `std::env::var` reads occur inside this method; all environment
    /// lookups go through `env_fn` for deterministic parallel unit testing.
    pub fn load_with_env(
        explicit_path: Option<&Path>,
        overrides: &CliConfigOverrides,
        env_fn: impl Fn(&str) -> Option<String>,
    ) -> Result<(Self, Option<PathBuf>), ConfigError> {
        Self::load_with_env_and_exe(explicit_path, overrides, env_fn, None)
    }

    /// Loads effective `AppConfig` with injected environment lookup and executable path
    /// (for deterministic testing of exe-relative bundled plugin discovery).
    pub fn load_with_env_and_exe(
        explicit_path: Option<&Path>,
        overrides: &CliConfigOverrides,
        env_fn: impl Fn(&str) -> Option<String>,
        exe_path: Option<&Path>,
    ) -> Result<(Self, Option<PathBuf>), ConfigError> {
        let mut cfg = Self::from_default_toml()?;
        let source_path = cfg.apply_file_overlay(explicit_path, &env_fn)?;
        cfg.apply_cli_overrides(overrides, &env_fn, exe_path);
        cfg.validate_bounds()?;
        cfg.validate_assets()?;
        Ok((cfg, source_path))
    }

    fn load_overlay_from_file(&mut self, path: &Path) -> Result<(), ConfigError> {
        let content = fs::read_to_string(path).map_err(|e| {
            ConfigError::new(format!("failed to read config '{}': {}", path.display(), e))
        })?;
        let overlay: PartialAppConfig = toml::from_str(&content).map_err(|e| {
            ConfigError::new(format!("invalid config '{}': {}", path.display(), e))
        })?;
        self.apply_partial(overlay);
        Ok(())
    }

    fn apply_file_overlay(
        &mut self,
        explicit_path: Option<&Path>,
        env_fn: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<PathBuf>, ConfigError> {
        if let Some(path) = explicit_path {
            self.load_overlay_from_file(path)?;
            return Ok(Some(path.to_path_buf()));
        }
        if let Some(default_path) = Self::default_config_path_with_env(env_fn) {
            if default_path.exists() {
                self.load_overlay_from_file(&default_path)?;
                return Ok(Some(default_path));
            }
        }
        Ok(None)
    }

    fn apply_cli_overrides(
        &mut self,
        overrides: &CliConfigOverrides,
        env_fn: &impl Fn(&str) -> Option<String>,
        exe_path: Option<&Path>,
    ) {
        if let Some(ref p) = overrides.theme_path {
            self.theme_path = Some(p.clone());
        }
        if let Some(ref p) = overrides.keymap_path {
            self.keymap_path = Some(p.clone());
        }
        if let Some(mode) = overrides.hex_width_mode {
            self.tui.hex_width_mode = mode;
        }
        if let Some(max_rb) = overrides.max_read_bytes {
            self.mcp.max_read_bytes = max_rb;
            if self.mcp.default_read_bytes > self.mcp.max_read_bytes {
                self.mcp.default_read_bytes = self.mcp.max_read_bytes;
            }
        }
        if let Some(ram) = overrides.max_ram_budget_bytes {
            self.backing.max_ram_budget_bytes = ram;
        }
        if let Some(hidden) = overrides.include_hidden {
            self.workspace.include_hidden = hidden;
        }
        if let Some(gitignore) = overrides.respect_gitignore {
            self.workspace.respect_gitignore = gitignore;
        }
        self.apply_plugin_overrides(overrides, env_fn, exe_path);
    }

    fn apply_plugin_overrides(
        &mut self,
        overrides: &CliConfigOverrides,
        env_fn: &impl Fn(&str) -> Option<String>,
        exe_path: Option<&Path>,
    ) {
        if overrides.no_plugins {
            self.plugins.auto_discover = false;
            self.plugins.plugin_dirs.clear();
            return;
        }
        let existing_dirs = std::mem::take(&mut self.plugins.plugin_dirs);
        let mut merged = Vec::new();
        for dir in &overrides.extra_plugin_dirs {
            if !merged.contains(dir) {
                merged.push(dir.clone());
            }
        }
        for dir in existing_dirs {
            if !merged.contains(&dir) {
                merged.push(dir);
            }
        }
        if self.plugins.auto_discover {
            for dir in Self::default_plugin_dirs_with_env_and_exe(env_fn, exe_path) {
                if !merged.contains(&dir) {
                    merged.push(dir);
                }
            }
        }
        self.plugins.plugin_dirs = merged;
    }

    /// Top-level convenience wrapper using `std::env::var` and `std::env::current_exe`
    /// at the `main.rs` boundary only.
    pub fn load(
        explicit_path: Option<&Path>,
        overrides: &CliConfigOverrides,
    ) -> Result<(Self, Option<PathBuf>), ConfigError> {
        let exe_path = std::env::current_exe().ok();
        Self::load_with_env_and_exe(
            explicit_path,
            overrides,
            |k| std::env::var(k).ok(),
            exe_path.as_deref(),
        )
    }

    pub fn load_theme(&self) -> Result<Theme, ConfigError> {
        match &self.theme_path {
            Some(path) => Theme::from_file(path).map_err(|e| {
                ConfigError::new(format!("invalid theme '{}': {}", path.display(), e))
            }),
            None => Ok(Theme::default_embedded()),
        }
    }

    pub fn load_keybindings(&self) -> Result<KeyBindings, ConfigError> {
        match &self.keymap_path {
            Some(path) => KeyBindings::from_file(path).map_err(|e| {
                ConfigError::new(format!("invalid keymap '{}': {}", path.display(), e))
            }),
            None => Ok(KeyBindings::default()),
        }
    }

    pub fn to_picker_config(&self) -> PickerConfig {
        PickerConfig {
            min_preview_width: 110,
            ignore_patterns: vec![
                "node_modules".to_string(),
                ".git".to_string(),
                "target".to_string(),
            ],
            use_gitignore: self.workspace.respect_gitignore,
            match_limit: self.workspace.max_entries.min(1000),
            preview_buffer_capacity: DEFAULT_FALLBACK_PAGE_SIZE,
            preview_context_offset: 64,
            search_chunk_size: DEFAULT_STREAM_CHUNK_BYTES,
        }
    }

    fn apply_partial(&mut self, overlay: PartialAppConfig) {
        if let Some(v) = overlay.theme_path {
            self.theme_path = Some(v);
        }
        if let Some(v) = overlay.keymap_path {
            self.keymap_path = Some(v);
        }
        if let Some(t) = overlay.tui {
            self.apply_partial_tui(t);
        }
        if let Some(m) = overlay.mcp {
            self.apply_partial_mcp(m);
        }
        if let Some(p) = overlay.plugins {
            if let Some(v) = p.auto_discover {
                self.plugins.auto_discover = v;
            }
            if let Some(v) = p.plugin_dirs {
                self.plugins.plugin_dirs = v;
            }
            if let Some(v) = p.disabled_plugins {
                self.plugins.disabled_plugins = v;
            }
        }
        if let Some(w) = overlay.workspace {
            if let Some(v) = w.max_entries {
                self.workspace.max_entries = v;
            }
            if let Some(v) = w.max_depth {
                self.workspace.max_depth = v;
            }
            if let Some(v) = w.include_hidden {
                self.workspace.include_hidden = v;
            }
            if let Some(v) = w.respect_gitignore {
                self.workspace.respect_gitignore = v;
            }
        }
        if let Some(b) = overlay.backing {
            if let Some(v) = b.mmap_min_bytes {
                self.backing.mmap_min_bytes = v;
            }
            if let Some(v) = b.max_ram_budget_bytes {
                self.backing.max_ram_budget_bytes = v;
            }
        }
    }

    fn apply_partial_tui(&mut self, t: PartialTuiConfig) {
        if let Some(v) = t.hex_width_mode {
            self.tui.hex_width_mode = v;
        }
        if let Some(v) = t.which_key_delay_ms {
            self.tui.which_key_delay_ms = v;
        }
        if let Some(v) = t.key_chord_timeout_ms {
            self.tui.key_chord_timeout_ms = v;
        }
        if let Some(v) = t.show_welcome_hints {
            self.tui.show_welcome_hints = v;
        }
    }

    fn apply_partial_mcp(&mut self, m: PartialMcpConfig) {
        if let Some(v) = m.default_read_bytes {
            self.mcp.default_read_bytes = v;
        }
        if let Some(v) = m.max_read_bytes {
            self.mcp.max_read_bytes = v;
        }
        if let Some(v) = m.max_list_files {
            self.mcp.max_list_files = v;
        }
        if let Some(v) = m.workspace_max_depth {
            self.mcp.workspace_max_depth = v;
        }
        if let Some(v) = m.default_search_max_matches {
            self.mcp.default_search_max_matches = v;
        }
        if let Some(v) = m.default_diff_max_diffs {
            self.mcp.default_diff_max_diffs = v;
        }
        if let Some(v) = m.default_viewport_rows {
            self.mcp.default_viewport_rows = v;
        }
        if let Some(v) = m.default_viewport_cols {
            self.mcp.default_viewport_cols = v;
        }
    }

    fn check_usize_bound(field: &str, value: usize, max: usize) -> Result<(), ConfigError> {
        if value == 0 || value > max {
            return Err(ConfigError::new(format!(
                "{} {} out of range (must be 1..={})",
                field, value, max
            )));
        }
        Ok(())
    }

    pub fn validate_bounds(&self) -> Result<(), ConfigError> {
        if let HexWidthMode::Fixed(n) = self.tui.hex_width_mode {
            Self::check_usize_bound("tui.hex_width_mode", n, HARD_MAX_HEX_WIDTH)?;
        }
        Self::check_usize_bound("mcp.max_read_bytes", self.mcp.max_read_bytes, HARD_MAX_MCP_READ_BYTES)?;
        Self::check_usize_bound("mcp.default_read_bytes", self.mcp.default_read_bytes, self.mcp.max_read_bytes)?;
        Self::check_usize_bound("mcp.max_list_files", self.mcp.max_list_files, HARD_MAX_WORKSPACE_ENTRIES)?;
        Self::check_usize_bound("mcp.workspace_max_depth", self.mcp.workspace_max_depth, HARD_MAX_WORKSPACE_DEPTH)?;
        Self::check_usize_bound("mcp.default_search_max_matches", self.mcp.default_search_max_matches, MAX_MCP_SEARCH_MATCHES)?;
        Self::check_usize_bound("mcp.default_diff_max_diffs", self.mcp.default_diff_max_diffs, MAX_MCP_DIFF_RUNS)?;
        Self::check_usize_bound("mcp.default_viewport_rows", self.mcp.default_viewport_rows, MAX_MCP_ROWS)?;
        Self::check_usize_bound("mcp.default_viewport_cols", self.mcp.default_viewport_cols, MAX_MCP_COLS)?;
        Self::check_usize_bound("workspace.max_entries", self.workspace.max_entries, HARD_MAX_WORKSPACE_ENTRIES)?;
        Self::check_usize_bound("workspace.max_depth", self.workspace.max_depth, HARD_MAX_WORKSPACE_DEPTH)?;
        if self.backing.max_ram_budget_bytes == 0 {
            return Err(ConfigError::new("backing.max_ram_budget_bytes must be > 0"));
        }
        Ok(())
    }

    fn validate_assets(&self) -> Result<(), ConfigError> {
        if let Some(ref theme_path) = self.theme_path {
            let _ = Theme::from_file(theme_path).map_err(|e| {
                ConfigError::new(format!("invalid theme '{}': {}", theme_path.display(), e))
            })?;
        }
        if let Some(ref keymap_path) = self.keymap_path {
            let _ = KeyBindings::from_file(keymap_path).map_err(|e| {
                ConfigError::new(format!("invalid keymap '{}': {}", keymap_path.display(), e))
            })?;
        }
        Ok(())
    }
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Atomically exports the embedded `default_config.toml` to `dest`.
///
/// - Guards against empty parent paths (bare relative filenames like `config.toml`).
/// - When `force == false`, uses `OpenOptions::create_new(true)` to fail atomically
///   with zero TOCTOU race if the file already exists.
/// - When `force == true`, writes to a uniquely named sibling temp file guarded by an
///   RAII unlink guard, calls `sync_all()`, and atomically renames into `dest`.
fn write_new_config_atomic(dest: &Path) -> Result<PathBuf, ConfigError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                ConfigError::new(format!(
                    "config file '{}' already exists (pass --force to overwrite)",
                    dest.display()
                ))
            } else {
                ConfigError::new(format!("failed to create config '{}': {}", dest.display(), e))
            }
        })?;
    file.write_all(DEFAULT_CONFIG_TOML.as_bytes()).map_err(|e| {
        ConfigError::new(format!("failed to write config '{}': {}", dest.display(), e))
    })?;
    file.sync_all().map_err(|e| {
        ConfigError::new(format!("failed to sync config '{}': {}", dest.display(), e))
    })?;
    Ok(dest.to_path_buf())
}

fn replace_config_atomic(dest: &Path) -> Result<PathBuf, ConfigError> {
    let parent_dir = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config.toml");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent_dir.join(format!(".{}.tmp.{}.{}", file_name, std::process::id(), seq));
    let mut guard = TempFileGuard::new(tmp_path.clone());

    let mut tmp = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| {
            ConfigError::new(format!(
                "failed to create temp file '{}': {}",
                tmp_path.display(),
                e
            ))
        })?;
    tmp.write_all(DEFAULT_CONFIG_TOML.as_bytes()).map_err(|e| {
        ConfigError::new(format!(
            "failed to write temp config '{}': {}",
            tmp_path.display(),
            e
        ))
    })?;
    tmp.sync_all().map_err(|e| {
        ConfigError::new(format!(
            "failed to sync temp config '{}': {}",
            tmp_path.display(),
            e
        ))
    })?;
    drop(tmp);

    fs::rename(&tmp_path, dest).map_err(|e| {
        ConfigError::new(format!(
            "failed to atomically replace config '{}': {}",
            dest.display(),
            e
        ))
    })?;
    guard.disarm();
    Ok(dest.to_path_buf())
}

pub fn export_default_config(dest: &Path, force: bool) -> Result<PathBuf, ConfigError> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                ConfigError::new(format!(
                    "failed to create directory '{}': {}",
                    parent.display(),
                    e
                ))
            })?;
        }
    }
    if force {
        replace_config_atomic(dest)
    } else {
        write_new_config_atomic(dest)
    }
}

/// Renders effective `AppConfig` as valid TOML prefixed strictly with `#` provenance
/// comments so output round-trips cleanly under `#[serde(deny_unknown_fields)]`.
pub fn render_effective_config_toml(
    cfg: &AppConfig,
    source: Option<&Path>,
) -> Result<String, ConfigError> {
    let body = toml::to_string_pretty(cfg)
        .map_err(|e| ConfigError::new(format!("failed to serialize effective config: {}", e)))?;
    let mut out = String::with_capacity(body.len() + 160);
    out.push_str("# Effective hexing-unit configuration\n");
    match source {
        Some(path) => {
            out.push_str(&format!("# Source: {}\n", path.display()));
        }
        None => {
            out.push_str("# Source: embedded defaults\n");
        }
    }
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn embedded_default_toml_parses_and_roundtrips() {
        let cfg = AppConfig::from_default_toml().expect("embedded TOML must parse");
        assert_eq!(cfg.tui.hex_width_mode, HexWidthMode::Pow2);
        assert_eq!(cfg.mcp.default_read_bytes, 4096);
        assert_eq!(cfg.mcp.max_read_bytes, 65536);

        let rendered = render_effective_config_toml(&cfg, None).expect("render TOML");
        assert!(rendered.starts_with("# Effective hexing-unit configuration"));
        let reparsed: AppConfig = toml::from_str(&rendered).expect("roundtrip must parse");
        assert_eq!(cfg, reparsed);
    }

    #[test]
    fn unknown_field_fails_loudly() {
        let tmp = std::env::temp_dir().join(format!(
            "hexing_cfg_unknown_{}.toml",
            std::process::id()
        ));
        fs::write(&tmp, "[tui]\nbogus_setting = true\n").unwrap();
        let res = AppConfig::load_with_env(Some(&tmp), &CliConfigOverrides::default(), empty_env);
        let _ = fs::remove_file(&tmp);
        assert!(res.is_err());
        let msg = res.unwrap_err().to_string();
        assert!(msg.contains("bogus_setting"), "unexpected err: {}", msg);
    }

    #[test]
    fn rejects_invalid_bounds_and_ceilings() {
        let mut cfg = AppConfig::from_default_toml().unwrap();
        cfg.tui.hex_width_mode = HexWidthMode::Fixed(0);
        assert!(cfg.validate_bounds().is_err());

        let mut cfg2 = AppConfig::from_default_toml().unwrap();
        cfg2.mcp.default_read_bytes = cfg2.mcp.max_read_bytes + 1;
        assert!(cfg2.validate_bounds().is_err());

        let mut cfg3 = AppConfig::from_default_toml().unwrap();
        cfg3.mcp.max_read_bytes = HARD_MAX_MCP_READ_BYTES + 1;
        assert!(cfg3.validate_bounds().is_err());
    }

    #[test]
    fn export_default_config_honors_force_and_bare_filename() {
        let dir = std::env::temp_dir().join(format!(
            "hexing_export_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("config.toml");

        export_default_config(&dest, false).expect("first export must succeed");
        assert!(export_default_config(&dest, false).is_err(), "must fail without --force");
        export_default_config(&dest, true).expect("overwrite with --force must succeed");

        let parsed: AppConfig =
            toml::from_str(&fs::read_to_string(&dest).unwrap()).expect("exported TOML valid");
        assert_eq!(parsed, AppConfig::from_default_toml().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_with_env_uses_injected_xdg_config_home() {
        let dir = std::env::temp_dir().join(format!(
            "hexing_xdg_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cfg_dir = dir.join("hexing-unit");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_file = cfg_dir.join("config.toml");
        fs::write(&cfg_file, "[mcp]\nmax_list_files = 42\n").unwrap();

        let dir_str = dir.to_string_lossy().to_string();
        let (cfg, src) = AppConfig::load_with_env(None, &CliConfigOverrides::default(), |k| {
            if k == "XDG_CONFIG_HOME" {
                Some(dir_str.clone())
            } else {
                None
            }
        })
        .expect("load from XDG");
        assert_eq!(cfg.mcp.max_list_files, 42);
        assert_eq!(src.as_deref(), Some(cfg_file.as_path()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exe_relative_plugin_dirs_resolves_portable_and_prefix_layouts() {
        assert!(AppConfig::exe_relative_plugin_dirs(None).is_empty());

        let prefix_dirs =
            AppConfig::exe_relative_plugin_dirs(Some(Path::new("/usr/local/bin/hexing-unit")));
        assert_eq!(
            prefix_dirs,
            vec![
                PathBuf::from("/usr/local/bin/plugins"),
                PathBuf::from("/usr/local/lib/hexing-unit/plugins"),
            ]
        );

        let portable_dirs =
            AppConfig::exe_relative_plugin_dirs(Some(Path::new("./hexing-unit")));
        assert_eq!(portable_dirs, vec![PathBuf::from("./plugins")]);
    }

    #[test]
    fn plugin_dir_precedence_prefers_cli_then_xdg_then_exe_relative() {
        let cli_dir = PathBuf::from("/custom/cli/plugins");
        let overrides = CliConfigOverrides {
            extra_plugin_dirs: vec![cli_dir.clone()],
            ..CliConfigOverrides::default()
        };
        let (cfg, _) = AppConfig::load_with_env_and_exe(
            None,
            &overrides,
            |k| match k {
                "XDG_CONFIG_HOME" => Some("/home/tester/.config".to_string()),
                "XDG_DATA_HOME" => Some("/home/tester/.local/share".to_string()),
                _ => None,
            },
            Some(Path::new("/opt/hexing/bin/hexing-unit")),
        )
        .expect("load with env and exe");

        assert_eq!(
            cfg.plugins.plugin_dirs,
            vec![
                cli_dir,
                PathBuf::from("/home/tester/.config/hexing-unit/plugins"),
                PathBuf::from("/home/tester/.local/share/hexing-unit/plugins"),
                PathBuf::from("/opt/hexing/bin/plugins"),
                PathBuf::from("/opt/hexing/lib/hexing-unit/plugins"),
            ]
        );

        let no_plugins = CliConfigOverrides {
            no_plugins: true,
            ..overrides
        };
        let (disabled_cfg, _) = AppConfig::load_with_env_and_exe(
            None,
            &no_plugins,
            |_| Some("/home/tester".to_string()),
            Some(Path::new("/opt/hexing/bin/hexing-unit")),
        )
        .expect("load with no_plugins");
        assert!(!disabled_cfg.plugins.auto_discover);
        assert!(disabled_cfg.plugins.plugin_dirs.is_empty());
    }
}
