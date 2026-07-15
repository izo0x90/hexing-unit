# INPUT_REFACTOR.md: Configuration-First Mode-Based Input Architecture

This document records the design specification and stone cold invariant for the unified, configuration-driven, mode-based keyboard input pipeline, supporting multi-key Vim combinations natively.

---

## 💎 The Stone Cold Invariant of Input

> **The keybinding configuration object (`KeyBindings`) is the single, absolute, and exclusive authority for defining all keyboard reactions in the application. Absolutely nothing can ever happen as a reaction to keyboard input unless it is explicitly defined as an action in and validated against this object.**

---

## 🛠️ Architecture Specification

### 1. Unified `AppAction` Enum
Every possible reaction to keyboard input in our application is represented as an explicit variant of `AppAction` inside `src/config.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppAction {
    Quit,
    MoveCursorLeft,
    MoveCursorRight,
    MoveCursorUp,
    MoveCursorDown,
    ScrollDownPage,
    ScrollUpPage,
    ScrollToTop,
    ScrollToBottom,
    ToggleViewMode,
    ToggleFuzzyFinder,
    ConfirmSelection,
    DismissFinder,
    
    // Explicit, configuration-governed actions for typing and text editing
    TypeChar(char),
    Backspace,
}
```

---

### 2. Symmetrical Input Modes (`InputMode`)
To support full Vim capabilities without ad-hoc magic flags or typing-mode collisions, we implement first-class modes:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputMode {
    Normal,
    Insert,
}
```

* **`Normal` Mode**: Standard navigational view mode. Key sequences like `j`/`k`, `gg`, or `<C-p>` trigger editor functions.
* **`Insert` Mode**: Input field entry. Standard typing keys fallback directly to typing characters; only configured system actions like `<Esc>` or `<C-p>` trigger commands.

---

### 3. Symmetrical Multi-Key Sequence Configuration
Mappings inside `KeyBindings` map an `InputMode` and a key sequence (`Vec<(KeyCode, KeyModifiers)>`) directly to a unified `AppAction`:

```rust
pub struct KeyBindings {
    /// Maps (InputMode, KeySequence) -> AppAction
    pub mappings: HashMap<(InputMode, Vec<(KeyCode, KeyModifiers)>), AppAction>,
}
```

#### 🔄 Many-to-One Key Sequence Mapping (Alternative Shortcuts)
Because mappings use the unique `(InputMode, KeySequence)` key tuple, it natively supports multiple alternative shortcuts (like Arrow Keys vs Vim keys) mapped to the exact same actions in the same mode:

```rust
let n = InputMode::Normal;
// Symmetrical Arrow Mappings
map.insert((n, vec![(KeyCode::Up, KeyModifiers::NONE)]), AppAction::MoveCursorUp);
map.insert((n, vec![(KeyCode::Down, KeyModifiers::NONE)]), AppAction::MoveCursorDown);

// Symmetrical Vim Mappings
map.insert((n, vec![(KeyCode::Char('k'), KeyModifiers::NONE)]), AppAction::MoveCursorUp);
map.insert((n, vec![(KeyCode::Char('j'), KeyModifiers::NONE)]), AppAction::MoveCursorDown);
```

#### 📝 Symmetrical Config Parsing (`nmap` / `imap`)
The user config parser recognizes mode-specific mappings:
* `nmap gg ScrollToTop` -> Maps `gg` in Normal mode.
* `imap <Esc> DismissFinder` -> Maps `<Esc>` in Insert mode.
* `imap <C-p> ToggleFuzzyFinder` -> Maps `<C-p>` in Insert mode.

---

### 4. Sequence Timing and Prefix Resolution
When evaluating accumulated keypresses, the resolver evaluates key sequences against the active `InputMode`:

```rust
pub enum SequenceResult {
    /// Symmetrical exact match found, and it is NOT a prefix of any longer mapping.
    /// Action executes INSTANTLY.
    Complete(AppAction),
    
    /// Ambiguous match: Symmetrical exact match found, but it is ALSO a prefix of a longer mapping (e.g., "j" vs "jj").
    /// We must wait up to `timeout_len_ms`. If a new key is pressed, we append and evaluate.
    /// If the timer expires with no keys, we execute the fallback action.
    Ambiguous(AppAction),
    
    /// Pure prefix: No exact match found yet, but it is a prefix of a longer mapping (e.g., single "g" for "gg").
    /// Wait up to `timeout_len_ms` for the next keystroke.
    Pending,
    
    /// No match found. Flush the accumulator.
    NoMatch,
}
```

#### ⚡ Resolving Sequences with Typing Interception Priority
In `Insert` mode, typing standard characters must occur **before** dictionary lookups to avoid colliding with Normal mode hotkeys:

```rust
impl KeyBindings {
    pub fn resolve_sequence(
        &self,
        mode: InputMode,
        seq: &[(KeyCode, KeyModifiers)],
    ) -> SequenceResult {
        // Step 1: Insert Mode standard character entry fallback
        if mode == InputMode::Insert && seq.len() == 1 {
            let (code, mods) = seq[0];
            match code {
                KeyCode::Char(c) => {
                    if !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT) {
                        return SequenceResult::Complete(AppAction::TypeChar(c));
                    }
                }
                KeyCode::Backspace => {
                    return SequenceResult::Complete(AppAction::Backspace);
                }
                _ => {}
            }
        }

        // Step 2: Direct lookup in mappings
        let exact_match = self.mappings.get(&(mode, seq.to_vec())).copied();

        // Step 3: Prefix scanning
        let is_prefix = self.mappings.keys().any(|(m, k)| {
            *m == mode && k.len() > seq.len() && k.starts_with(seq)
        });

        match (exact_match, is_prefix) {
            (Some(action), true) => SequenceResult::Ambiguous(action),
            (Some(action), false) => SequenceResult::Complete(action),
            (None, true) => SequenceResult::Pending,
            (None, false) => SequenceResult::NoMatch,
        }
    }
}
```

---

### 5. Symmetrical Accumulator Fallback Re-evaluation Rule
To prevent losing keys when typing rapid non-matching combinations (like typing `jk` quickly when `j` is ambiguous), the input processing loop implements the following rule:
* If a new keypress results in `SequenceResult::NoMatch`:
  * If we have a pending fallback action (e.g., `MoveCursorDown` from the ambiguous single `j`), we **execute that fallback action immediately**.
  * We then flush the accumulator, push the *new* keypress (`k`) as a new sequence, and evaluate it immediately.
  * *Outcome*: Typing `jk` quickly results in `MoveCursorDown` then `MoveCursorUp` being executed.

---

### 6. Decoupled Components Implementation
Components remain 100% decoupled from raw keycodes and are governed purely by actions:

```rust
pub trait Component {
    fn handle_action(
        &mut self,
        action: AppAction,
        file_view: Option<&mut BufferedFileView>,
        ctx: &mut AppContext,
    ) -> crate::Result<bool>;
}
```

This guarantees zero hardcoding, zero collision, and perfect configuration-first input processing.
