//! Concurrency & Thread-Safety Harness
//!
//! Verifies that `ViewTransformer` traits and implementations are fully object-safe,
//! `Send + Sync`, and thread-safe under high-contention multi-threaded execution
//! without shared state corruption, stale data leaks, or buffer bleeding.

use hexing_unit::config::Theme;
use hexing_unit::transformer::{HexSymbolTransformer, PlainTextTransformer, ViewTransformer};
use ratatui::text::Span;
use std::sync::{Arc, Mutex};
use std::thread;

mod common;

#[test]
fn test_shared_mutex_lock_contention() {
    let theme = Theme::default();
    let payload = Arc::new(common::create_test_payload(4096));

    let hex_box: Box<dyn ViewTransformer + 'static> = Box::new(HexSymbolTransformer::new());
    let plain_box: Box<dyn ViewTransformer + 'static> = Box::new(PlainTextTransformer::new());

    let hex_shared = Arc::new(Mutex::new(hex_box));
    let plain_shared = Arc::new(Mutex::new(plain_box));

    let mut handles = Vec::new();

    // Spawn 16 concurrent threads contending for shared mutex transformer
    for t_id in 0..16 {
        let hex_ref = Arc::clone(&hex_shared);
        let plain_ref = Arc::clone(&plain_shared);
        let payload_ref = Arc::clone(&payload);
        let theme_ref = theme;

        let handle = thread::spawn(move || {
            let offset = (t_id * 64) as u64;

            // Mutex access to HexSymbolTransformer
            {
                let mut guard = hex_ref.lock().expect("Hex Mutex poisoned!");
                let _ = guard.transform(&payload_ref, 16, offset, offset + 5, &[], None);
                assert!(guard.line_count() > 0);
                assert!(!guard.get_agent_representation().is_empty());

                let mut scratch: Vec<Span> = Vec::with_capacity(128);
                for p in 0..guard.panes().len() {
                    for l in 0..guard.line_count() {
                        guard.fill_pane_spans(p, l, &theme_ref, &mut scratch);
                        scratch.clear();
                    }
                }
            }

            // Mutex access to PlainTextTransformer
            {
                let mut guard = plain_ref.lock().expect("Plain Mutex poisoned!");
                let _ = guard.transform(&payload_ref, 16, offset, offset + 5, &[], None);
                assert!(guard.line_count() > 0);
                assert!(!guard.get_agent_representation().is_empty());

                let mut scratch: Vec<Span> = Vec::with_capacity(128);
                for p in 0..guard.panes().len() {
                    for l in 0..guard.line_count() {
                        guard.fill_pane_spans(p, l, &theme_ref, &mut scratch);
                        scratch.clear();
                    }
                }
            }
        });

        handles.push(handle);
    }

    for handle in handles {
        handle.join().expect("Worker thread panicked!");
    }
}

#[test]
fn test_lock_free_thread_local_pipelines_via_clone_box() {
    let theme = Theme::default();
    let payload = Arc::new(common::create_test_payload(8192));

    let hex_master: Box<dyn ViewTransformer + 'static> = Box::new(HexSymbolTransformer::new());
    let plain_master: Box<dyn ViewTransformer + 'static> = Box::new(PlainTextTransformer::new());

    let mut handles = Vec::new();

    // Spawn 16 worker threads, each receiving an isolated instance created via clone_box()
    for t_id in 0..16 {
        let mut hex_local = hex_master.clone_box();
        let mut plain_local = plain_master.clone_box();
        let payload_ref = Arc::clone(&payload);
        let theme_ref = theme;

        let handle = thread::spawn(move || {
            let offset = (t_id * 128) as u64;

            // Execute 100 transforms per thread on thread-local clean-slate instance
            for loop_idx in 0..100 {
                let dynamic_offset = offset + loop_idx;

                // Test HexSymbolTransformer thread-local pipeline
                let _ = hex_local.transform(
                    &payload_ref[0..512],
                    16,
                    dynamic_offset,
                    dynamic_offset,
                    &[],
                    None,
                );
                let hex_rep = hex_local.get_agent_representation();
                assert!(hex_rep.starts_with("start_offset: "));
                assert_eq!(hex_local.line_count(), 512 / 16);

                let mut hex_scratch: Vec<Span> = Vec::with_capacity(128);
                for p in 0..hex_local.panes().len() {
                    for l in 0..hex_local.line_count() {
                        hex_local.fill_pane_spans(p, l, &theme_ref, &mut hex_scratch);
                        hex_scratch.clear();
                    }
                }

                // Test PlainTextTransformer thread-local pipeline
                let _ = plain_local.transform(
                    &payload_ref[0..512],
                    16,
                    dynamic_offset,
                    dynamic_offset,
                    &[],
                    None,
                );
                let plain_rep = plain_local.get_agent_representation();
                assert!(plain_rep.starts_with("start_offset: "));
                assert!(plain_local.line_count() > 0);

                let mut plain_scratch: Vec<Span> = Vec::with_capacity(128);
                for p in 0..plain_local.panes().len() {
                    for l in 0..plain_local.line_count() {
                        plain_local.fill_pane_spans(p, l, &theme_ref, &mut plain_scratch);
                        plain_scratch.clear();
                    }
                }
            }
        });

        handles.push(handle);
    }

    for handle in handles {
        handle.join().expect("Thread-local pipeline thread panicked!");
    }
}
