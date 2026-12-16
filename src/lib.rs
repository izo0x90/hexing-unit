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
pub mod backing;
pub mod buffered_file;
pub mod config;
pub mod engine;
pub mod error;
pub mod logo_data;
pub mod mcp;
pub(crate) mod mcp_schemas;
pub(crate) mod mcp_transport;
pub mod os_io;
pub mod picker;
pub mod plugin;
pub mod search;
pub mod search_stream;
pub mod slots;
pub mod toon;
pub mod transformer;
pub mod ui;
pub mod welcome;

pub use self::error::{Error, Result};
