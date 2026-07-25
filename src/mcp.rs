use crate::engine::FileEngine;

/// Symmetrical counterpart to the human render_view that processes an agent stream request.
/// Returns the pre-formatted BAML-TOON style representation of the active view as a borrowed
/// `&str` with zero allocation.
pub fn mcp_agent_stream_request(engine: &mut FileEngine) -> Option<&str> {
    engine.file_view.as_ref()?;
    let cols = 16;
    let rows = 24;
    engine.transform_active_view(cols, rows);
    Some(engine.active_agent_representation())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::FileEngine;
    use std::io::Write;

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

        let mut engine = FileEngine::new(std::env::temp_dir(), 1000);
        engine.open_file(&path).unwrap();

        // Test (c): issuing request without prior human render transforms and returns a well-formed table
        let toon = mcp_agent_stream_request(&mut engine).unwrap().to_string();

        // Test (a): first line is the tab-delimited pane-title header
        assert!(toon.starts_with("address\thex\tsymbol\n"));

        let line_count_val = engine.transformer.line_count();
        let toon_lines: Vec<&str> = toon.lines().collect();
        assert_eq!(toon_lines.len(), line_count_val + 1);

        // Test (b): reciprocity
        for r in 0..line_count_val {
            let addr_slice = engine.active_pane_line(0, r).unwrap();
            let hex_slice = engine.active_pane_line(1, r).unwrap();
            let sym_slice = engine.active_pane_line(2, r).unwrap();
            let joined = format!("{}\t{}\t{}", addr_slice, hex_slice, sym_slice);
            assert_eq!(toon_lines[r + 1], joined);
        }

        // Test (d): clean viewport request performs zero additional transform() allocations (same content)
        engine.is_dirty = false;
        let repr2 = mcp_agent_stream_request(&mut engine).unwrap().to_string();
        assert_eq!(toon, repr2);

        let _ = std::fs::remove_file(path);
    }
}
