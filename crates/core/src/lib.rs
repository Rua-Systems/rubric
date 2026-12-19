//! Rubric core. Everything here works without a window, so it is tested
//! without one.
pub mod fs;
pub mod location;
pub mod runtime;
pub mod search;
pub mod text;

/// The product's display name. Rename the app here.
pub const APP_NAME: &str = "Rubric";
/// Lowercase name used for folders, files and the binary.
pub const APP_ID: &str = "rubric";
