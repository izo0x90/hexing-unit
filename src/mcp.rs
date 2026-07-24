use crate::ui::{UIApp, AppLayer};

/// Symmetrical counterpart to the human render_view that processes an agent stream request.
/// Returns the pre-formatted BAML-TOON style representation of the active view as a borrowed
/// `&str` with zero allocation.
pub fn mcp_agent_stream_request(app: &mut UIApp) -> Option<&str> {
    let cols = app.bytes_per_line().unwrap_or(16);
    let rows = app.visible_rows().unwrap_or(24);
    let is_dirty = app.is_dirty();

    let has_transformed = {
        let layer = app.layers.first_mut()?;
        match layer {
            AppLayer::Hex { file_view, transformer, .. } | AppLayer::PlainText { file_view, transformer, .. } => {
                file_view.resize(cols, rows);

                let start_offset = (file_view.buffer_offset() + file_view.start as u64) as usize;

                if is_dirty || transformer.line_count() == 0 {
                    let bytes = file_view.active_bytes();
                    transformer.transform(bytes, cols, start_offset);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    };

    if has_transformed {
        app.set_dirty(false);
    }

    let layer = app.layers.first_mut()?;
    match layer {
        AppLayer::Hex { transformer, .. } | AppLayer::PlainText { transformer, .. } => {
            Some(transformer.get_agent_representation())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::UIApp;
    use crate::config::PickerConfig;
    use crate::buffered_file::{BufferedFile, BufferedFileView};
    use std::fs::File;
    use std::io::Write;
    use ratatui::layout::Rect;

    fn create_temp_test_file(name: &str, content: &[u8]) -> std::path::PathBuf {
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
    fn test_mcp_agent_stream_request_behavior() {
        let content = b"hello world from mcp agent!";
        let path = create_temp_test_file("hexing_test_mcp.txt", content);
        let file = File::open(&path).unwrap();

        let bf = BufferedFile::new(file, 100);
        let fv = BufferedFileView::new(bf, 16).unwrap();

        let initial_size = Rect::new(0, 0, 80, 24);
        let mut app = UIApp::new(
            Some(fv),
            Some(path.clone()),
            PickerConfig::default(),
            1000,
            initial_size,
        );

        // Test (c): issuing request without prior human render transforms and returns a well-formed table
        let toon = mcp_agent_stream_request(&mut app).unwrap().to_string();

        // Test (a): first line is the tab-delimited pane-title header
        assert!(toon.starts_with("address\thex\tsymbol\n"));

        // data-row count matches transformer line_count()
        let line_count_val = {
            if let AppLayer::Hex { transformer, .. } = &app.layers[0] {
                transformer.line_count()
            } else {
                panic!("Expected Hex layer");
            }
        };
        // header row + data rows
        let toon_lines: Vec<&str> = toon.lines().collect();
        assert_eq!(toon_lines.len(), line_count_val + 1);

        // Test (b): reciprocity
        if let AppLayer::Hex { transformer, .. } = &app.layers[0] {
            for r in 0..line_count_val {
                let addr_slice = transformer.get_pane_line(0, r).unwrap();
                let hex_slice = transformer.get_pane_line(1, r).unwrap();
                let sym_slice = transformer.get_pane_line(2, r).unwrap();
                let joined = format!("{}\t{}\t{}", addr_slice, hex_slice, sym_slice);
                assert_eq!(toon_lines[r + 1], joined);
            }
        }

        // Test (d): clean viewport request performs zero additional transform() allocations (same content)
        // Set app to clean
        app.set_dirty(false);
        let repr2 = mcp_agent_stream_request(&mut app).unwrap().to_string();
        assert_eq!(toon, repr2);

        let _ = std::fs::remove_file(path);
    }
}
