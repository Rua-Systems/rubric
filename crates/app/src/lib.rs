//! The Rubric desktop editor. The binary in `main.rs` only parses arguments
//! and opens a window; everything else lives here so it can be tested in
//! headless windows.
pub mod actions;
pub mod buffer;
pub mod file_tree;
pub mod find_bar;
pub mod output;
pub mod picker;
pub mod preview;
pub mod project_search;
pub mod prompts;
pub mod remote;
pub mod theme;
pub mod tools;
pub mod workspace;

/// Installs the theme, key bindings and menus.
pub fn init(cx: &mut gpui_kit::App) {
	gpui_kit::init(cx);
	theme::init(cx);
	actions::bind_keys(cx);
	actions::install_menus(cx);
}
