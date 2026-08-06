# 📖 Complete Zero-Copy Pure Memory Symmetrical Search Plan

This document details the symmetrical, zero-copy, pure-memory in-file search plan designed to integrate `fff_grep` directly with the memory-cached scroll buffer.

---

## 🏗️ 1. Zero-Copy Shared Memory Cache (`src/buffered_file.rs`)

To eliminate redundant memory copies and high allocations when triggering search, the file cache is stored inside an `Arc<Vec<u8>>` wrapper.

### Type Updates
```rust
use std::sync::Arc;

pub struct BufferedFile {
    file: File,
    has_data: bool,
    buffer_start_offset_in_file: u64,
    size: usize,
    pub buffer: Arc<Vec<u8>>, // Zero-copy thread-safe cache
}
```

### Buffer Mutation Protection
When scrolls or manual viewport jumps trigger data loading from disk, the buffer needs to be mutated. We obtain exclusive mutable access via `Arc::get_mut`:
```rust
let buffer = Arc::get_mut(&mut self.buffer)
    .expect("Concurrency violation: Active search thread still holding buffer reference!");
```
This check is guaranteed to succeed because any active search thread is cancelled and joined *prior* to executing the data load.

---

## 🔍 2. Symmetrical Single-Slice Search (`src/search.rs`)

Rather than partitioning the buffer (which creates split-line bugs, requires overlap-deduplication, and complicates offset math), we perform **exactly two fast, undivided slice searches** relative to the active cursor index $C$:

```
            [0 ───────────────────────────── buffer_len]
┌───────────────────────────────────────┬───────────────────────────────────────┐
│          Backward Slice               │             Forward Slice             │
│    `&buffer_data[0..cursor_idx]`      │   `&buffer_data[cursor_idx..size]`    │
└───────────────────────────────────────┴───────────────────────────────────────┘
                                     Cursor (C)
```

### 2.1 Forward Scan Slice
*   **Target Slice**: `&buffer_data[cursor_idx..buffer_len]`
*   **File Offset Translation**:
    $$\text{absolute\_file\_offset} = \text{buffer\_start\_offset} + \text{cursor\_idx} + \text{SinkMatch::absolute\_byte\_offset()}$$
*   **Limits**: The custom `Sink` tracks collected matches. Once the count reaches the forward target limit, it returns `Ok(false)` to immediately stop scanning.

### 2.2 Backward Scan Slice
*   **Target Slice**: `&buffer_data[0..cursor_idx]`
*   **File Offset Translation**:
    $$\text{absolute\_file\_offset} = \text{buffer\_start\_offset} + \text{SinkMatch::absolute\_byte\_offset()}$$
*   **Centering/Closeness**:
    `fff_grep` scans from left to right. Since the matches closest to our cursor are naturally at the end of the collected list, we scan the entire backward slice in one fast SIMD sweep and keep the **last** `(match_limit / 2) + 1` matches.

---

## ⚡ 3. Immediate Cancellation and Thread Joining (`src/ui.rs`)

To ensure the search halts instantly when the user shifts the viewport, we manage the lifecycle of the search thread inside `UIApp`.

### Type Update
```rust
pub struct UIApp {
    ...
    pub grep_thread: Option<std::thread::JoinHandle<()>>,
    ...
}
```

### Centralized Cancellation Hook
```rust
pub fn cancel_and_join_search(&mut self) {
    if let Some(ref token) = self.grep_state.cancel_token {
        token.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(handle) = self.grep_thread.take() {
        let _ = handle.join();
    }
    self.grep_state.is_searching = false;
}
```

### Hook Invocation Triggers
We invoke `self.cancel_and_join_search()` in:
1.  `dispatch_action`: Prior to processing cursor navigation, page scrolls, or jumps that would shift the viewport.
2.  `handle_signal`: Prior to handling system tasks such as `LoadFile`, `PlainTextScrollUp`, or any offset shifts.

---

## 🛠️ 4. Code Integration Specifications

### Matcher Wrapper
```rust
pub struct RegexMatcher(pub regex::bytes::Regex);

impl fff_grep::Matcher for RegexMatcher {
    type Error = regex::Error;

    #[inline]
    fn find_at(&self, haystack: &[u8], at: usize) -> Result<Option<fff_grep::Match>, Self::Error> {
        Ok(self.0.find_at(haystack, at).map(|m| fff_grep::Match::new(m.start(), m.end())))
    }
}
```

### High-Performance `GrepSink`
```rust
struct GrepSink {
    file_path: PathBuf,
    chunk_start_file_offset: u64,
    buffer_data: Arc<Vec<u8>>,
    buffer_start_offset: u64,
    re: regex::bytes::Regex,
    matches: Vec<GrepMatch>,
    target_count: usize,
    cancel_token: Arc<AtomicBool>,
}

impl fff_grep::Sink for GrepSink {
    type Error = crate::Error;

    fn matched(&mut self, _searcher: &fff_grep::Searcher, mat: &fff_grep::SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.cancel_token.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(false); // Halt fff_grep Searcher instantly
        }

        let linebuf = mat.bytes();
        let line_offset_in_haystack = mat.absolute_byte_offset();
        let line_start_file_offset = self.chunk_start_file_offset + line_offset_in_haystack;

        if let Some(m) = self.re.find(linebuf) {
            let start_abs = line_start_file_offset + m.start() as u64;
            let end_abs = line_start_file_offset + m.end() as u64;
            let preview = extract_preview(&self.buffer_data, self.buffer_start_offset, start_abs, end_abs);

            self.matches.push(GrepMatch {
                file_path: self.file_path.clone(),
                start: start_abs,
                end: end_abs,
                preview,
            });
        }

        Ok(self.matches.len() < self.target_count)
    }
}
```