//! Rubric core. Everything here works without a window, so it is tested
//! without one.
pub mod ai;
pub mod brackets;
pub mod comment;
pub mod completion;
pub mod config;
pub mod document;
pub mod fs;
pub mod fuzzy;
pub mod language;
pub mod location;
pub mod lsp;
pub mod markdown;
pub mod profile;
pub mod recovery;
pub mod runtime;
pub mod search;
pub mod ssh;
pub mod text;
pub mod trust;

/// The product's display name. Rename the app here.
pub const APP_NAME: &str = "Rubric";
/// Lowercase name used for folders, files and the binary.
pub const APP_ID: &str = "rubric";
