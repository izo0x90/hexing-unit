#![allow(
    unknown_lints,
    clippy::manual_clamp,
    clippy::explicit_counter_loop,
    clippy::if_same_then_else,
    clippy::too_many_arguments,
    clippy::collapsible_match,
    clippy::needless_range_loop,
    clippy::items_after_test_module,
    clippy::bool_assert_comparison,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::while_let_on_iterator,
    clippy::derivable_impls,
    clippy::large_const_arrays,
    clippy::manual_is_multiple_of,
    clippy::new_without_default
)]

pub mod abi;
pub mod app_config;
pub mod backing;
pub mod buffered_file;
pub mod capabilities;
pub mod cli;
pub(crate) mod cli_ops;
pub mod cli_transform;
pub mod config;
pub mod cross_slot;
pub mod diff_stream;
pub mod engine;
pub(crate) mod engine_cross_slot;
pub mod error;
pub mod hex_pattern;
pub mod inspector;
pub mod logo_data;
pub mod mcp;
pub(crate) mod mcp_cross_slot;
pub(crate) mod mcp_schemas;
pub(crate) mod mcp_tools;
pub(crate) mod mcp_toon;
pub(crate) mod mcp_transform;
pub(crate) mod mcp_transport;
pub mod os_io;
pub mod picker;
pub mod plugin;
pub mod plugin_source;
pub mod plugin_tools;
pub mod search;
pub mod search_context;
pub mod search_stream;
pub(crate) mod search_stream_pread;
pub mod slot_derived;
pub mod slots;
pub mod theme;
pub mod toon;
pub mod transform;
pub mod transform_dsl;
pub mod transformer;
pub mod ui;
pub mod ui_inspector;
pub mod ui_overlays;
pub mod ui_transform;
pub mod welcome;
pub mod workspace_walk;

pub use self::error::{Error, Result};
