# Integrating `fff-search` (Fast File Finder)

This document details the architectural design and implementation strategy for integrating the high-performance Rust crate `fff-search` (developed by Dmitriy Kovalenko) into our custom hex and content viewer. This integration provides two major features:
1. **Workspace Fuzzy Finder (`<C-p>`)** to open files dynamically.
2. **High-Performance In-File Grep (`/`)** to search content in giant files.

---

## 🛠️ Dependency Specification

To incorporate the library, we will add the following dependency to `Cargo.toml`:

```toml
[dependencies]
fff-search = "0.9.6"
```

---

## 🏗️ Architectural Core Components

`fff-search` is structured as a high-performance SDK with native multithreading and filesystem watchers. We will utilize these specific components:

### 1. `fff_search::file_picker::FilePicker`
- **Purpose**: Manages filesystem indexing, Git status caching, and file lists.
- **Background Threading**: Automatically runs directories index scans in a background worker, meaning typing stays fluid and fully decoupled from the TUI rendering loop.
- **Real-Time Watcher**: Watches the local filesystem for added, renamed, or deleted files to keep the in-memory indexes in sync.

### 2. `fff_search::frecency::FrecencyTracker`
- **Purpose**: An LMDB-backed database tracker that ranks files based on access frequency and recency.
- **Location Option**: Can be saved in `~/.config/hexing_unit/frecency` to intelligently float frequently edited files to the top across sessions.

### 3. `fff_search::grep::GrepEngine`
- **Purpose**: A SIMD/Aho-Corasick optimized scanner for deep content search.
- **Grep Modes**: Supports plain-text, regex, and fuzzy matching.

---

## 🔍 Feature 1: Workspace Fuzzy Finder (`<C-p>`)

Allows a user to quickly search and select a file to open from the active directory.

### 🎨 Layout & UX Design Specs

We will render the fuzzy finder as a floating centered popup modal. When the finder is active, the underlying screen (whether it's the welcome hydrologic simulation or an active hex view) will continue rendering underneath but with a dimmed or framed styling to give a true **Neovim Telescope** aesthetic.

#### 🖥️ Side-by-Side Responsive Layout (Terminal Width $\ge$ Cutoff)
```
┌────────────────────────────────────────────────────────────────────────┐
│                              Fuzzy Finder                              │
├───────────────────────────────────┬────────────────────────────────────┤
│ Search: src/wel_                  │ Preview: src/welcome.rs            │
├───────────────────────────────────┼────────────────────────────────────┤
│ > src/welcome.rs                  │ 0000 │ 49 6d 70 6c │ Impl │
│   src/ui.rs                       │ 0008 │ 65 6d 65 6e │ emen │
│   src/config.rs                   │ 0010 │ 74 20 73 70 │ t sp │
│   src/main.rs                     │ 0018 │ 6c 61 73 68 │ lash │
│                                   │                                    │
└───────────────────────────────────┴────────────────────────────────────┘
```

#### 📱 Collapsed Layout (Terminal Width $<$ Cutoff)
```
┌───────────────────────────────────┐
│            Fuzzy Finder           │
├───────────────────────────────────┤
│ Search: src/wel_                  │
├───────────────────────────────────┤
│ > src/welcome.rs                  │
│   src/ui.rs                       │
│   src/config.rs                   │
│   src/main.rs                     │
└───────────────────────────────────┘
```

### 📐 Configuration & CLI Overrides (`src/config.rs` & `src/main.rs`)

We will add a clean, configurable settings structure for the file picker.

1. **Introduce `PickerConfig` in `src/config.rs`:**
   ```rust
   #[derive(Debug, Clone)]
   pub struct PickerConfig {
       pub min_preview_width: u16,
       pub ignore_patterns: Vec<String>,
       pub use_gitignore: bool,
   }

   impl Default for PickerConfig {
       fn default() -> Self {
           Self {
               min_preview_width: 110, // Default cutoff width for side-by-side preview
               ignore_patterns: vec![
                   "node_modules".to_string(),
                   ".git".to_string(),
                   "target".to_string(),
               ],
               use_gitignore: true,
           }
       }
   }
   ```

2. **Add `ViewMode::FuzzyFinder` to `src/config.rs`:**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub enum ViewMode {
       Welcome,
       Hex,
       PlainText,
       FuzzyFinder, // State indicating the fuzzy finder overlay is active
   }
   ```

3. **Add `Args` support in `src/main.rs` (using `clap`):**
   Allows command-line override of settings:
   - `--picker-min-width <WIDTH>`: Set custom terminal width cutoff.
   - `--picker-ignore <PATTERNS>`: Comma-separated list of folders/files to ignore.
   - `--no-gitignore`: Disable gitignore-based searching.

---

## 🏗️ Fuzzy Finder Component (`src/fuzzy_finder.rs`)

To keep everything strictly decoupled and organized by responsibility, we will create a dedicated `src/fuzzy_finder.rs` file.

1. **State Definition:**
   ```rust
   use std::path::PathBuf;
   use crate::buffered_file::BufferedFileView;
   use fff_search::SharedFilePicker;

   pub struct FuzzyFinderComponent {
       pub query: String,
       pub cursor: usize,
       pub results: Vec<String>,
       pub active: bool,
       pub file_picker: Option<SharedFilePicker>,
       
       // Extensible Preview State
       pub preview_mode: PreviewMode,
       pub preview_path: Option<PathBuf>,
       pub preview_view: Option<BufferedFileView>,
   }

   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub enum PreviewMode {
       Hex,
       PlainText,
       AutoDetect,
   }
   ```

2. **Modular Preview Loading (Reusing our File Chunk Engine!):**
   When navigating up/down the list, we will instantiate a small, temporary `BufferedFileView` (capped at 1KB) to instantly load only the top chunk of the hovered file, fully avoiding high memory allocations:
   ```rust
   impl FuzzyFinderComponent {
       pub fn update_preview(&mut self, cols: usize) {
           let selected_path = match self.results.get(self.cursor) {
               Some(p) => PathBuf::from(p),
               None => {
                   self.preview_view = None;
                   self.preview_path = None;
                   return;
               }
           };

           // Avoid reloading if we are already hovering over the same file
           if Some(&selected_path) == self.preview_path.as_ref() {
               return;
           }

           self.preview_path = Some(selected_path.clone());
           
           // Instantly open the file safely (with error checking to prevent permission crashes)
           match std::fs::OpenOptions::new().read(true).open(&selected_path) {
               Ok(file) => {
                   let buff_file = crate::buffered_file::BufferedFile::new(file, 1024); // Capped at 1KB
                   if let Ok(view) = BufferedFileView::new(buff_file, cols) {
                       self.preview_view = Some(view);
                   } else {
                       self.preview_view = None;
                   }
               }
               Err(_) => {
                   self.preview_view = None; // Renders elegant "Permission Denied" in UI
               }
           }
       }
   }
   ```

---

## 🖥️ Adaptive TUI Rendering (`src/fuzzy_finder.rs`)

We will build a custom renderer for our centered Telescope-style layout.

1. **Determine Placement via Percentages:**
   ```rust
   fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
       let popup_layout = Layout::default()
           .direction(Direction::Vertical)
           .constraints([
               Constraint::Percentage((100 - percent_y) / 2),
               Constraint::Percentage(percent_y),
               Constraint::Percentage((100 - percent_y) / 2),
           ])
           .split(r);

       Layout::default()
           .direction(Direction::Horizontal)
           .constraints([
               Constraint::Percentage((100 - percent_x) / 2),
               Constraint::Percentage(percent_x),
               Constraint::Percentage((100 - percent_x) / 2),
           ])
           .split(popup_layout[1])[1]
   }
   ```

2. **Width-Based Cutoff Splitting:**
   ```rust
   let popup_area = centered_rect(85, 80, frame.area());
   
   let is_preview_active = popup_area.width >= picker_config.min_preview_width;

   let columns = if is_preview_active {
       Layout::default()
           .direction(Direction::Horizontal)
           .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
           .split(popup_area)
   } else {
       vec![popup_area]
   };
   ```

3. **Drawing the Left Panel (Search Input + Results):**
   - Render a bordered `Block` titled "Search Files" containing `query` and a simulated cursor `|`.
   - Render a list of matches where the active item `cursor` is highlighted with a custom prefix `>` and a styled background.

4. **Drawing the Right Panel (Hex Preview):**
   - If `is_preview_active` is true, render a bordered `Block` titled "Preview".
   - If `self.preview_view` is present, call `split_to_lines(cols)` to fetch the parsed preview lines.
   - Format and paint address and hex columns cleanly using the exact style tokens from `self.theme`!

---

## 🔗 Routing Key Events & UI Overlay Integration (`src/ui.rs`)

We will integrate the component seamlessly into `src/ui.rs`.

1. **Keep Track of Background View State:**
   In `UIApp`, we add a field:
   ```rust
   pub background_view: ViewMode,
   ```

2. **Toggle the Finder Modal:**
   - When the keybinding `<C-p>` is pressed:
     ```rust
     self.background_view = self.active_view;
     self.active_view = ViewMode::FuzzyFinder;
     ```
   - When selecting a file with `Enter` or closing with `<Esc>`:
     ```rust
     self.active_view = self.background_view;
     ```

3. **Render Layering:**
   In `render_view()`, we first render the background view, and then overlay the fuzzy finder:
   ```rust
   fn render_view(&mut self, frame: &mut Frame, _event_option: Option<Event>) {
       let view_to_render = if self.active_view == ViewMode::FuzzyFinder {
           self.background_view
       } else {
           self.active_view
       };

       // Render background view
       match view_to_render {
           ViewMode::Welcome => self.welcome_component.render(frame, &self.theme, &self.bindings),
           _ => { ... } // Render regular Hex/PlainText views
       }

       // Overlay the Fuzzy Finder centered modal on top!
       if self.active_view == ViewMode::FuzzyFinder {
           self.fuzzy_finder_component.render(frame, &self.theme, &self.picker_config);
       }
   }
   ```

---

## ⚡ Feature 2: SIMD-Optimized Giant File Search (`/`)

Enables high-performance searching of plain-text or binary bytes inside the current active file, combining a lightweight inline search with an interactive matches picker modal.

### 📐 1. Bounded Window Pagination & Configuration

To prevent Out-Of-Memory (OOM) conditions on giant files, matches are loaded into memory in bounded pages rather than scanning the entire file at once.

1. **Configurable Match Limit**:
   We define a configurable parameter `match_limit` (default: `1000`) inside `PickerConfig`:
   ```rust
   pub struct PickerConfig {
       pub min_preview_width: u16,
       pub ignore_patterns: Vec<String>,
       pub use_gitignore: bool,
       pub match_limit: usize, // Ceiling for loaded matches
   }
   ```
   This is customizable in config files and overridable via the command-line flag `--match-limit <LIMIT>`.

2. **Grep Search State**:
   ```rust
   pub struct GrepMatch {
       pub file_path: PathBuf, // Target file path
       pub start: u64,         // Absolute starting byte offset of the match
       pub end: u64,           // Absolute ending byte offset of the match (exclusive)
       pub preview: String,    // Snippet containing the match for rendering
   }

   pub struct GrepSearchState {
       pub query: String,
       pub matches: Vec<GrepMatch>,           // Current bounded page of matches
       pub active_match_index: Option<usize>, // Navigational cursor for 'n'/'N' jumps
       pub is_searching: bool,                // Triggers loading spinners
       pub has_more_forward: bool,            // Indicator for next page sentinels
       pub has_more_backward: bool,           // Indicator for previous page sentinels
       pub cancel_token: Option<Arc<AtomicBool>>,
       pub receiver: Option<Receiver<Vec<GrepMatch>>>,
   }
   ```

---

### 🔄 2. Symmetrical "Limit + 1" Bidirectional Search

When searching, we divide the active match limit $L$ (e.g., `1000`) into two symmetric halves of size $L/2$ (e.g., `500`) relative to the active cursor position $C$. This guarantees true bidirectional context upon search completion:

```
[Beginning of File] 
        ◄─── [Backward Scan: L/2 + 1] ─── Cursor (C) ─── [Forward Scan: L/2 + 1] ───►
                                                                                    [End of File]
```

1. **Forward Scan**: Scan forward from $C$ for up to $(L/2) + 1$ matches. If exactly $(L/2) + 1$ are found, `has_more_forward = true`, and the $(L/2)+1$-th match offset is saved as the forward boundary.
2. **Backward Scan**: Scan backward from $C$ for up to $(L/2) + 1$ matches. If exactly $(L/2) + 1$ are found, `has_more_backward = true`, and the $(L/2)+1$-th match offset is saved as the backward boundary.
3. **Centering**: The match closest to the starting cursor is set as the active match in the center of the list.

---

### ⌨️ 3. Explicit Cancellation (`<C-c>`)

To avoid hijacking the `<Esc>` key (which must remain free for standard TUI navigation and modal dismissals), we introduce an explicit cancellation binding:

*   **Action**: `AppAction::CancelSearch` mapped to **`<C-c>`** (Control+C) by default.
*   **Behavior**:
    *   *During Active Search*: Triggers the thread-safe `cancel_token`, drops the receiver channel, and restores the standard TUI footer.
    *   *After Search Completes*: Clears all active matches and highlights from the screen, returning the status bar to normal.

---

### 🖥️ 4. Symmetrical Matches Picker Modal (`g/`)

Pressing **`g/`** opens a Telescope-style dual-pane matches picker modal populated with the active query and loaded page of matches.

```
┌────────────────────────────────────────────────────────┐
│  [Picker] Mode: LOCAL MATCHES                          │
├────────────────────────────────────────────────────────┤
│ Search: /error_                                        │
├────────────────────────────────────────────────────────┤
│ ▲ [... Load Previous 500 Matches ... ]  (If has_prev)  │
│   [0x00003fa0] "404 - File Not Found"                  │
│ > [0x00004f24] "Permission Denied"                     │
│   [0x00009ec0] "Timeout error occurred"                │
│ ▼ [... Load Next 500 Matches ... ]      (If has_next)  │
└────────────────────────────────────────────────────────┘
```

1. **Sentinel Page Triggers**:
   * **`▲ Load Previous`**: Appears at the top of the list if `has_more_backward` is true. Scrolling to or selecting it triggers a background load of the previous $L/2$ matches.
   * **`▼ Load Next`**: Appears at the bottom of the list if `has_more_forward` is true. Selecting it triggers a background load of the next $L/2$ matches.
2. **Synchronized Previews**: Scrolling the left panel moves the right preview pane centered around the highlighted match offset.
3. **Unified Navigation**: Closing the picker with `<Esc>` retains the loaded page, allowing the user to seamlessly resume inline jumps with `n` and `N`.

---

## 🔀 Section 2.5: Symmetrical Query Parsing & Unicode Mapping

To unify hex searches, string searches, and regular expressions with standard Vim-style muscle memory, the search engine processes input queries through a unified parsing pipeline.

### 1. Symmetrical Query Translation
We detect the user's search intent based on syntax patterns within the clean query string:
- **Hexadecimal Byte Pattern**: If the query contains hex markers (e.g., `\xff\xd8`) or consists of space-separated hex character pairs (e.g., `49 6d 70`), we decode it into a raw byte sequence (`Vec<u8>`). This sequence is compiled as a literal byte-regex with Unicode Case-Folding disabled (`(?-u)`).
- **Text String Pattern**: Otherwise, the pattern is encoded directly as standard UTF-8 bytes and compiled with Unicode Case-Folding enabled (`(?iu)`).

### 2. Vim-Style Modifier Suffixes
Instead of implementing complex manual parsing loops, we translate inline suffixes directly into standard byte-regex modifiers before compilation:
- `pattern\c` (Case-Insensitive) -> translated to `(?i)pattern` (or `(?iu)pattern` for text).
- `pattern\C` (Case-Sensitive) -> translated to `(?-i)pattern`.
- **Smart-Case Fallback**: If neither flag is present, case-insensitivity is automatically enabled *only* if the query string contains zero uppercase characters, matching Vim's default behavior.

### 3. Multibyte Character Alignment & Drift Prevention
Cyrillic, Emoji, and other multi-byte Unicode characters are searched as their exact UTF-8 byte sequences.
- **The Safety Guarantee**: Because our string-column viewport (in `src/buffered_file.rs`) parses bytes into cells via prefix-scanning using `std::str::from_utf8`, the starting offset returned by the regex scanner points exactly to the leading byte cell on screen.
- **Zero Drift**: Subsequent continuation bytes (rendered as group-underlined `›` characters) flow naturally after the cursor, guaranteeing zero layout drift, zero cursor sync errors, and zero character-splitting panics.

### 4. Type-Safe AST Flag Analysis (No String-Matching Hacks)
To determine if a user has explicitly provided inline flags like `(?i)` or scoped inline flags like `(?i:abc)`, we completely avoid string-matching or stringification hacks (such as `.to_string().contains("i")`). 

Instead, we use `regex-syntax`'s native AST `Visitor` trait to traverse the abstract syntax tree and match against strongly-typed `Flag` enum variants directly.

```rust
use regex_syntax::ast::{Ast, GroupKind, FlagsItemKind, Flag, Error, Visitor, visit};

#[derive(Debug, Default)]
pub struct QueryFlagsTracker {
    pub has_case_insensitive: bool,
    pub has_multiline: bool,
    pub has_dot_all: bool,
    pub has_ignore_whitespace: bool,
    pub has_unicode: bool,
    pub has_negations: bool,
}

impl Visitor for QueryFlagsTracker {
    type Output = Self;
    type Err = Error;

    fn finish(self) -> Result<Self::Output, Self::Err> {
        Ok(self)
    }

    fn visit_pre(&mut self, ast: &Ast) -> Result<(), Self::Err> {
        let mut process_flags = |items: &[regex_syntax::ast::FlagsItem]| {
            for item in items {
                match item.kind {
                    FlagsItemKind::Negation => {
                        self.has_negations = true;
                    }
                    FlagsItemKind::Flag(flag) => {
                        match flag {
                            Flag::CaseInsensitive => self.has_case_insensitive = true,
                            Flag::MultiLine => self.has_multiline = true,
                            Flag::DotMatchesNewLine => self.has_dot_all = true,
                            Flag::IgnoreWhitespace => self.has_ignore_whitespace = true,
                            Flag::Unicode => self.has_unicode = true,
                            _ => {}
                        }
                    }
                }
            }
        };

        match ast {
            Ast::Flags(flags) => process_flags(&flags.flags.items),
            Ast::Group(group) => {
                if let GroupKind::NonCapturing(ref flags) = group.kind {
                    process_flags(&flags.items);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
```

This guarantees that we can query any regex flag natively with full type-safety.

---

## 🧱 Core Files & Separation of Responsibilities

To keep our architecture clean and completely decoupled without unnecessary file system bloat, the entire search and picker UI is divided into exactly **two core files**:

### 1. `src/search.rs` (The Core Backend Engines)
This file is completely headless and has **zero knowledge** of TUI layouts, viewport areas, grids, or widgets. It handles all computational, thread-driven search logic:
*   **Query Compiler (`ParsedSearchQuery`)**: Translates query strings (with Vim-style `\c`/`\C` flags and smart-case detection) or decoded hex bytes into thread-safe, SIMD-capable, Unicode-configured byte-regexes.
*   **File Search Engine (`FileSearchEngine`)**: Wraps `SharedFilePicker` to handle asynchronous workspace directory scanning, frecency indexing, and fuzzy file searching.
*   **Content Search Engine (`GrepSearchEngine`)**: Coordinates background OS threads (`std::thread::spawn`), cancellation tokens (`Arc<AtomicBool>`), and bidirectional limit-capped ($L/2+1$) segment scanning.
*   **Symmetrical "Limit + 1" Scanning**: Instructs the background scanner to stop as soon as it gathers $L/2+1$ matches forward and backward from the cursor offset, checking boundary overflows.
*   **Explicit Cancellation (`<C-c>`)**: Aborts running background threads via cancel tokens and drops channel receivers, safely restoring TUI statuses.

### 2. `src/picker.rs` (The Unified UI Modal)
*This replaces and refactors `src/fuzzy_finder.rs`.*
This file manages all visual widgets and pop-up layouts, keeping it completely separated from heavy background scans:
*   **Symmetrical Telescope Layout**: Calculates centered coordinates (`centered_rect(85, 80, area)`), clears background characters via `Clear` widget, and splits the viewport into columns (45% search list, 55% live hex preview pane) with automatic collapsing on narrow screens.
*   **Generic Item Presentation**: Operates on a unified `PickerItem` abstraction, allowing it to display either workspace filenames or matched grep lines with hex offsets.
*   **Symmetrical Paging Sentinels**: Draws the scrollable `▲ Load Previous` / `▼ Load Next` boundaries when displaying matches, triggering next-page loads on the search engine.
*   **Unified Highlights**: Exits picker via `<Esc>` while preserving the loaded matches, allowing instant inline `n`/`N` navigation on that exact same batch of matches.

#### 🛡️ Feature-Preservation & Helper Specifications:
We must implement these helpers on `PickerItem` to avoid losing any of the existing configurability and styling during refactoring:

```rust
impl PickerItem {
    /// Returns the absolute filesystem path of the hovered item.
    pub fn target_path(&self, base_dir: &std::path::Path) -> std::path::PathBuf {
        match self {
            PickerItem::File { path, .. } => base_dir.join(path),
            PickerItem::GrepMatch(m) => m.file_path.clone(),
        }
    }

    /// Returns the text preview shown in the search result list pane.
    pub fn display_string(&self) -> String {
        match self {
            PickerItem::File { relative_display, .. } => relative_display.clone(),
            PickerItem::GrepMatch(m) => {
                format!("[0x{:08x}] {}", m.start, m.preview.trim())
            }
        }
    }

    /// Returns the exact byte boundaries to highlight inside the live preview pane.
    pub fn highlight_range(&self) -> Option<(u64, u64)> {
        match self {
            PickerItem::File { .. } => None,
            PickerItem::GrepMatch(m) => Some((m.start, m.end)),
        }
    }
}
```

This ensures we retain 1-to-1 parity for address, hex digits, and character highlights under all standard theme colors.

---

## 🛡️ Design & Safety Considerations

- **Non-Blocking Execution**: Scanning runs strictly on a background OS thread (`std::thread::spawn`), keeping the TUI fluid and rendering responsive spinners.
- **Automatic Cancellation**: If the user starts a new search or changes files, any old running background search thread is automatically aborted via its cancel token to prevent disk thrashing.
- **OOM Prevention**: Forcing strict $L/2 + 1$ scans ensures near-instantaneous responses and completely flat memory footprints even on multi-gigabyte or terabyte files.
- **Graceful Error Handling**: Fallbacks elegantly catch file permission errors, empty search parameters, and missing active files.
