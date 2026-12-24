use std::fs;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use hexing_unit::config::{AppAction, InputMode, KeyBindings, Theme, TuiRuntimeConfig};
use hexing_unit::engine::FileEngine;
use hexing_unit::picker::PickerMode;
use hexing_unit::ui::{AppLayer, AppSignal, UIApp};
use hexing_unit::ui_overlays::{
    ActiveModal, PollScheduleInputs, build_help_modal_lines, next_poll_timeout,
    parse_goto_offset_input,
};
use hexing_unit::welcome::WelcomeComponent;

fn make_temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("hexing_stage7_{}_{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn drain_pending(app: &mut UIApp) {
    while let Some(sig) = app.pending_signal.take() {
        app.execute_pending_signal(sig).unwrap();
    }
}

#[test]
fn test_idle_cpu_poll_schedule_blocks_indefinitely_when_static() {
    // Completely static file view -> None (blocks indefinitely => 0% idle CPU)
    let idle = next_poll_timeout(PollScheduleInputs {
        has_welcome_animation: false,
        is_searching: false,
        has_pending_chord: false,
        has_ambiguous_fallback: false,
        chord_elapsed: None,
        which_key_visible: false,
        which_key_delay_ms: 250,
        key_chord_timeout_ms: 500,
    });
    assert_eq!(idle, None);

    // Once calm which-key is already visible (no ambiguous fallback), poll blocks indefinitely again!
    let calm_visible = next_poll_timeout(PollScheduleInputs {
        has_welcome_animation: false,
        is_searching: false,
        has_pending_chord: true,
        has_ambiguous_fallback: false,
        chord_elapsed: Some(Duration::from_millis(400)),
        which_key_visible: true,
        which_key_delay_ms: 250,
        key_chord_timeout_ms: 500,
    });
    assert_eq!(calm_visible, None);

    // Before which-key delay elapses, wakes up for remaining delay
    let waiting_hint = next_poll_timeout(PollScheduleInputs {
        has_welcome_animation: false,
        is_searching: false,
        has_pending_chord: true,
        has_ambiguous_fallback: false,
        chord_elapsed: Some(Duration::from_millis(100)),
        which_key_visible: false,
        which_key_delay_ms: 250,
        key_chord_timeout_ms: 500,
    });
    assert_eq!(waiting_hint, Some(Duration::from_millis(150)));

    // Welcome screen wakes at animation tick rate
    let welcome = next_poll_timeout(PollScheduleInputs {
        has_welcome_animation: true,
        is_searching: false,
        has_pending_chord: false,
        has_ambiguous_fallback: false,
        chord_elapsed: None,
        which_key_visible: false,
        which_key_delay_ms: 250,
        key_chord_timeout_ms: 500,
    });
    assert!(welcome.is_some());
}

#[test]
fn test_calm_which_key_never_cancels_pending_chord_and_esc_cancels() {
    let dir = make_temp_dir("which_key");
    let path = dir.join("sample.bin");
    fs::write(&path, vec![0x41u8; 256]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));

    // Static open file -> current_poll_timeout is None (0% idle CPU)
    assert_eq!(app.current_poll_timeout(), None);

    // Press 'g' (pure Pending prefix)
    let g = (KeyCode::Char('g'), KeyModifiers::NONE);
    app.sequence_accumulator.push(g);
    app.last_key_time = Some(Instant::now() - Duration::from_secs(5));
    app.resolve_and_dispatch_key(g.0, g.1, InputMode::Normal)
        .unwrap();
    assert_eq!(app.sequence_accumulator, vec![g]);
    assert!(app.ambiguous_fallback.is_none());

    // Even 5 seconds later, check_key_timeout MUST NOT clear the Pending chord — it reveals which-key!
    app.check_key_timeout().unwrap();
    assert_eq!(app.sequence_accumulator, vec![g]);
    assert!(app.which_key_visible);
    assert_eq!(app.current_poll_timeout(), None);

    // Live continuations for 'g' include '/', 's', 'm', 'd', 'x', 'S', 'g'
    let conts = app
        .config
        .bindings
        .continuations_for_prefix(InputMode::Normal, &app.sequence_accumulator);
    assert!(conts.iter().any(|(k, a)| k == "m" && *a == AppAction::TogglePinsPicker));
    assert!(conts.iter().any(|(k, a)| k == "d" && *a == AppAction::CompareSlots));

    // Pressing Esc cancels the pending chord cleanly without exiting
    let esc = (KeyCode::Esc, KeyModifiers::NONE);
    app.sequence_accumulator.push(esc);
    app.resolve_and_dispatch_key(esc.0, esc.1, InputMode::Normal)
        .unwrap();
    assert!(app.sequence_accumulator.is_empty());
    assert!(!app.which_key_visible);
    assert!(!app.is_exiting());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_help_modal_live_keybindings_and_q_closes_without_quitting() {
    let dir = make_temp_dir("help_modal");
    let path = dir.join("sample.bin");
    fs::write(&path, b"0123456789ABCDEF").unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let mut cfg = TuiRuntimeConfig::default();
    // Remap OpenGotoPrompt to 'Z' — help modal MUST reflect live binding, never hardcoded ':'
    cfg.bindings.mappings.retain(|_, v| *v != AppAction::OpenGotoPrompt);
    cfg.bindings.mappings.insert(
        (InputMode::Normal, vec![(KeyCode::Char('Z'), KeyModifiers::SHIFT)]),
        AppAction::OpenGotoPrompt,
    );

    let lines = build_help_modal_lines(&Theme::default(), &cfg.bindings);
    let rendered: String = lines
        .iter()
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("<S-Z>"));
    assert!(rendered.contains("Goto Offset Prompt"));

    let mut app = UIApp::new(engine, cfg, Rect::new(0, 0, 80, 24));
    app.dispatch_action(AppAction::ShowHelpModal).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 0 });

    // Pressing 'q' (AppAction::Quit) while Help is open closes Help WITHOUT quitting app!
    app.dispatch_action(AppAction::Quit).unwrap();
    assert_eq!(app.active_modal, ActiveModal::None);
    assert!(!app.is_exiting());

    // Pressing 'q' again when modal is closed exits cleanly
    app.dispatch_action(AppAction::Quit).unwrap();
    assert!(app.is_exiting());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_goto_offset_parser_and_modal_end_to_end() {
    assert_eq!(parse_goto_offset_input("0x100", 0, 10000).unwrap(), 256);
    assert_eq!(parse_goto_offset_input("4KiB", 0, 10000).unwrap(), 4096);
    assert_eq!(parse_goto_offset_input("+16", 100, 10000).unwrap(), 116);
    assert_eq!(parse_goto_offset_input("-0x10", 100, 10000).unwrap(), 84);
    assert_eq!(parse_goto_offset_input("50%", 0, 1001).unwrap(), 500);
    assert!(parse_goto_offset_input("", 0, 1000).is_err());
    assert!(parse_goto_offset_input("not_a_number", 0, 1000).is_err());

    let dir = make_temp_dir("goto_modal");
    let path = dir.join("goto.bin");
    fs::write(&path, vec![0x55u8; 4096]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));

    app.dispatch_action(AppAction::OpenGotoPrompt).unwrap();
    assert!(matches!(app.active_modal, ActiveModal::Goto { .. }));
    assert_eq!(app.input_mode, InputMode::Insert);

    for ch in "0x200".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();
    drain_pending(&mut app);

    assert_eq!(app.active_modal, ActiveModal::None);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.get_cursor_offset(), 0x200);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_grep_picker_jump_syncs_active_match_index_p0() {
    let dir = make_temp_dir("grep_sync");
    let path = dir.join("matches.txt");
    let mut payload = vec![b'.'; 1024];
    payload[0x40..0x46].copy_from_slice(b"NEEDLE");
    payload[0x120..0x126].copy_from_slice(b"NEEDLE");
    fs::write(&path, &payload).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let res = engine.search_sync("NEEDLE".to_string(), 0, 100, 4096).unwrap();
    assert_eq!(res.matches.len(), 2);

    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    // Simulate having stepped to match #2 (index 1)
    app.engine.grep_state.active_match_index = Some(1);

    // Jump back to match #1 (0x40) via LoadFileAtOffset (same signal emitted by g/ Matches Picker)
    app.handle_signal(AppSignal::LoadFileAtOffset(path.clone(), 0x40), 16, 20)
        .unwrap();
    drain_pending(&mut app);

    assert_eq!(app.get_cursor_offset(), 0x40);
    assert_eq!(app.engine.grep_state.active_match_index, Some(0));

    // Pressing 'n' now cleanly advances to match #2 (0x120)
    app.dispatch_action(AppAction::NextMatch).unwrap();
    drain_pending(&mut app);
    assert_eq!(app.engine.grep_state.active_match_index, Some(1));
    assert_eq!(app.get_cursor_offset(), 0x120);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_pins_diff_and_cross_slot_search_tui_actions() {
    let dir = make_temp_dir("track4_actions");
    let p1 = dir.join("a.bin");
    let p2 = dir.join("b.bin");
    let mut a = vec![b'A'; 512];
    let mut b = vec![b'A'; 512];
    a[0x20..0x25].copy_from_slice(b"TOKEN");
    b[0x20..0x25].copy_from_slice(b"TOKEN");
    b[0x80] = b'X';
    b[0x100] = b'Y';
    fs::write(&p1, &a).unwrap();
    fs::write(&p2, &b).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_slot_with_options(&p1, None, None, None, true).unwrap();
    engine.open_slot_with_options(&p2, None, None, None, false).unwrap();

    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));

    // 'm' pins region at cursor, 'gm' opens Pins picker, 'm' again unpins
    app.dispatch_action(AppAction::TogglePinRegion).unwrap();
    assert_eq!(app.engine.slots.focus_slot_ref().unwrap().pinned_regions.len(), 1);

    app.dispatch_action(AppAction::TogglePinsPicker).unwrap();
    assert!(app.layers.iter().any(|l| matches!(l, AppLayer::FuzzyFinder(p) if p.mode == PickerMode::Pins && p.items.len() == 1)));
    // Close picker via Esc
    app.dispatch_action(AppAction::DismissFinder).unwrap();

    app.dispatch_action(AppAction::TogglePinRegion).unwrap();
    assert!(app.engine.slots.focus_slot_ref().unwrap().pinned_regions.is_empty());

    // 'gd' compares slots and jumps to first diff (0x80); ']d' advances to second diff (0x100)
    app.dispatch_action(AppAction::CompareSlots).unwrap();
    assert!(app.engine.compare_state.is_some());
    assert_eq!(app.get_cursor_offset(), 0x80);

    app.dispatch_action(AppAction::NextDiff).unwrap();
    assert_eq!(app.get_cursor_offset(), 0x100);

    app.dispatch_action(AppAction::PrevDiff).unwrap();
    assert_eq!(app.get_cursor_offset(), 0x80);

    // 'gS' Cross-Slot Search modal finds TOKEN in both slots and opens picker
    app.dispatch_action(AppAction::CrossSlotSearch).unwrap();
    assert!(matches!(app.active_modal, ActiveModal::CrossSlotSearch { .. }));
    for ch in "TOKEN".chars() {
        app.dispatch_action(AppAction::TypeChar(ch)).unwrap();
    }
    app.dispatch_action(AppAction::ConfirmSelection).unwrap();
    assert_eq!(app.active_modal, ActiveModal::None);
    assert!(app.layers.iter().any(|l| matches!(l, AppLayer::FuzzyFinder(p) if p.items.len() == 2)));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_welcome_show_hints_toggle() {
    let theme = Theme::default();
    let bindings = KeyBindings::default();

    let mut w_on = WelcomeComponent::new();
    let mut term_on = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term_on
        .draw(|f| w_on.render(f, &theme, &bindings, true))
        .unwrap();
    let bottom_on: String = (0..80)
        .map(|x| term_on.backend().buffer()[(x, 23)].symbol())
        .collect();
    assert!(bottom_on.contains("Open File"));
    assert!(bottom_on.contains("Help"));

    let mut w_off = WelcomeComponent::new();
    let mut term_off = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term_off
        .draw(|f| w_off.render(f, &theme, &bindings, false))
        .unwrap();
    let bottom_off: String = (0..80)
        .map(|x| term_off.backend().buffer()[(x, 23)].symbol())
        .collect();
    assert!(!bottom_off.contains("Open File"));
    assert!(!bottom_off.contains("Help"));
}

#[test]
fn test_ambiguous_chord_no_busy_spin_and_help_scroll_and_deterministic_shortcuts() {
    // 1. Ambiguous chord after which_key_delay_ms (250ms) but before key_chord_timeout_ms (500ms)
    //    must wait for remaining key_chord_timeout_ms (200ms), NOT busy-spin at 1ms!
    let wait = next_poll_timeout(PollScheduleInputs {
        has_welcome_animation: false,
        is_searching: false,
        has_pending_chord: true,
        has_ambiguous_fallback: true,
        chord_elapsed: Some(Duration::from_millis(300)),
        which_key_visible: false,
        which_key_delay_ms: 250,
        key_chord_timeout_ms: 500,
    });
    assert_eq!(wait, Some(Duration::from_millis(200)));

    // 2. Deterministic shortcut selection prefers 'h' over 'Left', and user remapping wins
    let defaults = KeyBindings::default();
    assert_eq!(defaults.get_shortcut_string(AppAction::MoveCursorLeft), "h");
    assert_eq!(defaults.get_shortcut_string(AppAction::MoveCursorDown), "j");
    let remapped = KeyBindings::from_str_with_source("nmap Z OpenGotoPrompt\n", "test").unwrap();
    assert_eq!(remapped.get_shortcut_string(AppAction::OpenGotoPrompt), "<S-Z>");

    // 3. parse_goto_offset_input rejects signed percentages and avoids overflow at u64::MAX
    assert!(parse_goto_offset_input("+50%", 0, 1000).is_err());
    assert!(parse_goto_offset_input("-50%", 0, 1000).is_err());
    assert_eq!(parse_goto_offset_input("50%", 0, u64::MAX).unwrap(), (u64::MAX - 1) / 2);

    // 4. Help modal scrolls via MoveCursorDown/Up/Page actions and wraps which-key across rows
    let dir = make_temp_dir("help_scroll");
    let path = dir.join("sample.bin");
    fs::write(&path, b"0123456789ABCDEF").unwrap();
    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 80, 24));
    app.dispatch_action(AppAction::ShowHelpModal).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 0 });
    app.dispatch_action(AppAction::MoveCursorDown).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 1 });
    app.dispatch_action(AppAction::ScrollDownPage).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 9 });
    app.dispatch_action(AppAction::MoveCursorUp).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 8 });
    app.dispatch_action(AppAction::ScrollToTop).unwrap();
    assert_eq!(app.active_modal, ActiveModal::Help { scroll: 0 });

    // 5. Multi-row which-key bar wraps all 'g' continuations visibly on an 80-col terminal
    let theme = Theme::default();
    let g_prefix = vec![(KeyCode::Char('g'), KeyModifiers::NONE)];
    let conts = defaults.continuations_for_prefix(InputMode::Normal, &g_prefix);
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| {
        hexing_unit::ui_overlays::render_which_key_bar(
            f,
            Rect::new(0, 0, 80, 24),
            &theme,
            &defaults,
            "g",
            &conts,
        );
    })
    .unwrap();
    let mut screen = String::new();
    for y in 0..24 {
        for x in 0..80 {
            screen.push_str(term.backend().buffer()[(x, y)].symbol());
        }
        screen.push('\n');
    }
    assert!(screen.contains("[d]"));
    assert!(screen.contains("[m]"));
    assert!(screen.contains("[x]"));

    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn test_tui_resize_resyncs_hex_cursor_when_cols_shrink() {
    let dir = make_temp_dir("tui_resize_cursor_sync");
    let path = dir.join("sample.bin");
    fs::write(&path, vec![0x41u8; 256]).unwrap();

    let mut engine = FileEngine::new(dir.clone(), 4096);
    engine.open_file(&path).unwrap();
    let mut app = UIApp::new(engine, TuiRuntimeConfig::default(), Rect::new(0, 0, 130, 24));
    app.execute_pending_signal(hexing_unit::ui::AppSignal::JumpToOffset(10))
        .unwrap();

    let mut term = Terminal::new(TestBackend::new(130, 24)).unwrap();
    term.draw(|f| app.render_view(f)).unwrap();
    let wide_cols = app.bytes_per_line().unwrap();
    assert!(wide_cols >= 16, "expected >=16 cols at 130 width, got {}", wide_cols);

    term.backend_mut().resize(70, 20);
    term.draw(|f| app.render_view(f)).unwrap();
    let narrow_cols = app.bytes_per_line().unwrap();
    assert!(narrow_cols < 10, "expected <10 cols at 70 width, got {}", narrow_cols);

    if let Some(hexing_unit::ui::AppLayer::View(lv)) = app.layers.first() {
        assert_eq!(lv.component.local_cursor_offset(narrow_cols), 10);
    } else {
        panic!("expected base View layer");
    }

    let _ = fs::remove_dir_all(&dir);
}
