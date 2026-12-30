//! The user's config: one TOML file in the standard config folder of the OS.
//!
//! A broken file never stops Rubric: loading returns the defaults plus an
//! error with the line, column and reason.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "config.toml";

/// The folder that holds the config file and user profiles:
/// `%APPDATA%\rubric` on Windows, `~/.config/rubric` on Linux.
pub fn config_dir() -> Option<PathBuf> {
	dirs::config_dir().map(|dir| dir.join(crate::APP_ID))
}

pub fn config_path() -> Option<PathBuf> {
	config_dir().map(|dir| dir.join(FILE_NAME))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
	pub editor: EditorConfig,
	pub preview: PreviewConfig,
	/// Language servers by name.
	pub lsp: BTreeMap<String, LspServerConfig>,
	pub ai: AiConfig,
	pub ssh: SshConfig,
	/// Folder overrides: a folder (as `path` or `ssh-alias:/path`) to the
	/// name of the profile it uses, or `"none"`.
	pub profile_overrides: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EditorConfig {
	/// Monospace font. Empty means the platform default.
	pub font_family: String,
	pub font_size: f32,
	pub tab_width: usize,
	/// Indent with spaces in files whose indentation cannot be detected.
	pub insert_spaces: bool,
	pub soft_wrap: bool,
	pub show_sidebar: bool,
}

impl Default for EditorConfig {
	fn default() -> Self {
		Self {
			font_family: String::new(),
			font_size: 14.0,
			tab_width: 4,
			insert_spaces: true,
			soft_wrap: false,
			show_sidebar: true,
		}
	}
}

/// The Markdown preview.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewConfig {
	/// How Markdown files open.
	pub open: PreviewOpen,
	pub font_size: f32,
	/// The editor and the preview beside it scroll together.
	pub scroll_sync: bool,
	/// Load images from the web without asking.
	pub web_images: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewOpen {
	/// Only the editor.
	#[default]
	Editor,
	/// The editor with the preview beside it.
	Side,
	/// Only the preview.
	Preview,
}

impl Default for PreviewConfig {
	fn default() -> Self {
		Self {
			open: PreviewOpen::Editor,
			font_size: 15.0,
			scroll_sync: true,
			web_images: false,
		}
	}
}

/// One language server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LspServerConfig {
	/// Program and arguments, for example
	/// `["typescript-language-server", "--stdio"]`.
	pub command: Vec<String>,
	/// Language ids this server handles.
	pub languages: Vec<String>,
	/// Files that mark the server's project folder, nearest first wins.
	/// Empty means the folder that was opened.
	pub root_markers: Vec<String>,
	/// Sent as `initializationOptions`.
	pub initialization_options: Option<toml::Value>,
	/// Sent with `workspace/didChangeConfiguration`.
	pub settings: Option<toml::Value>,
	/// Shown when the program is missing.
	pub install: Option<String>,
	pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiConfig {
	pub enabled: bool,
	/// The full URL of the completion endpoint.
	pub endpoint: String,
	pub model: String,
	/// The name of the environment variable that holds the API key. The key
	/// itself never goes into the config.
	pub api_key_env: String,
	/// The request format. Only `"fim"` exists.
	pub format: String,
	pub debounce_ms: u64,
	pub max_prefix_chars: usize,
	pub max_suffix_chars: usize,
	pub max_tokens: u32,
	pub timeout_ms: u64,
	/// Extra glob patterns of files never sent.
	pub exclude: Vec<String>,
}

impl Default for AiConfig {
	fn default() -> Self {
		Self {
			enabled: false,
			endpoint: String::new(),
			model: String::new(),
			api_key_env: String::new(),
			format: "fim".into(),
			debounce_ms: 300,
			max_prefix_chars: 3000,
			max_suffix_chars: 1000,
			max_tokens: 64,
			timeout_ms: 10_000,
			exclude: Vec::new(),
		}
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshConfig {
	/// Seconds between keepalive messages.
	pub keepalive_secs: u64,
	/// Seconds to wait for a connection.
	pub connect_timeout_secs: u64,
}

impl Default for SshConfig {
	fn default() -> Self {
		Self {
			keepalive_secs: 15,
			connect_timeout_secs: 15,
		}
	}
}

/// Why the config could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
	pub path: PathBuf,
	/// 1-based, when the error has a place.
	pub line: Option<usize>,
	pub column: Option<usize>,
	pub message: String,
}

impl std::fmt::Display for ConfigError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match (self.line, self.column) {
			(Some(line), Some(column)) => write!(
				f,
				"{}:{line}:{column}: {}",
				self.path.display(),
				self.message
			),
			_ => write!(f, "{}: {}", self.path.display(), self.message),
		}
	}
}

/// The result of loading: always a usable config.
#[derive(Clone, Debug)]
pub struct Loaded {
	pub config: Config,
	pub error: Option<ConfigError>,
}

/// Parses config text. `path` is only used in error messages.
pub fn parse(text: &str, path: &Path) -> Result<Config, ConfigError> {
	let config: Config = toml::from_str(text).map_err(|err| {
		let (line, column) = match err.span() {
			Some(span) => {
				let (line, column) = line_column(text, span.start);
				(Some(line), Some(column))
			}
			None => (None, None),
		};
		ConfigError {
			path: path.to_path_buf(),
			line,
			column,
			message: plain_message(err.message()),
		}
	})?;
	validate(&config).map_err(|message| ConfigError {
		path: path.to_path_buf(),
		line: None,
		column: None,
		message,
	})?;
	Ok(config)
}

/// The parser's message in words for people: Rust type names become what
/// the config file calls them.
fn plain_message(message: &str) -> String {
	let mut message = message.trim().to_string();
	for (rust, plain) in [
		("expected f32", "expected a number"),
		("expected f64", "expected a number"),
		("expected u8", "expected a whole number"),
		("expected u16", "expected a whole number"),
		("expected u32", "expected a whole number"),
		("expected u64", "expected a whole number"),
		("expected usize", "expected a whole number"),
		("expected i64", "expected a whole number"),
	] {
		message = message.replace(rust, plain);
	}
	message
}

fn validate(config: &Config) -> Result<(), String> {
	let editor = &config.editor;
	if !(6.0..=72.0).contains(&editor.font_size) {
		return Err(format!(
			"editor.font_size must be between 6 and 72, not {}",
			editor.font_size
		));
	}
	if !(1..=16).contains(&editor.tab_width) {
		return Err(format!(
			"editor.tab_width must be between 1 and 16, not {}",
			editor.tab_width
		));
	}
	if !(6.0..=72.0).contains(&config.preview.font_size) {
		return Err(format!(
			"preview.font_size must be between 6 and 72, not {}",
			config.preview.font_size
		));
	}
	for (name, server) in &config.lsp {
		if server.command.is_empty() {
			return Err(format!("lsp.{name}.command must name a program"));
		}
		if server.languages.is_empty() {
			return Err(format!(
				"lsp.{name}.languages must list at least one language"
			));
		}
	}
	if config.ai.enabled {
		if config.ai.endpoint.is_empty() {
			return Err("ai.endpoint is required when ai.enabled is true".into());
		}
		if config.ai.format != "fim" {
			return Err(format!(
				"ai.format \"{}\" is not supported; use \"fim\"",
				config.ai.format
			));
		}
		crate::ai::endpoint::check(&config.ai.endpoint).map_err(|err| err.to_string())?;
		if config.ai.api_key_env.contains(char::is_whitespace)
			|| config.ai.api_key_env.contains('=')
		{
			return Err(
				"ai.api_key_env must be the name of an environment variable, not the key".into(),
			);
		}
	}
	crate::ai::Policy::new(&config.ai.exclude).map_err(|err| format!("{err:#}"))?;
	Ok(())
}

/// Loads the config file. A missing file gives the defaults without error.
pub fn load(path: &Path) -> Loaded {
	match std::fs::read_to_string(path) {
		Ok(text) => match parse(&text, path) {
			Ok(config) => Loaded {
				config,
				error: None,
			},
			Err(error) => Loaded {
				config: Config::default(),
				error: Some(error),
			},
		},
		Err(err) if err.kind() == std::io::ErrorKind::NotFound => Loaded {
			config: Config::default(),
			error: None,
		},
		Err(err) => Loaded {
			config: Config::default(),
			error: Some(ConfigError {
				path: path.to_path_buf(),
				line: None,
				column: None,
				message: err.to_string(),
			}),
		},
	}
}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_column(text: &str, offset: usize) -> (usize, usize) {
	let offset = offset.min(text.len());
	let before = &text[..text.floor_char_boundary(offset)];
	let line = before.matches('\n').count() + 1;
	let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
	let column = before[line_start..].chars().count() + 1;
	(line, column)
}

/// The text written when the user opens a config that does not exist yet.
pub const TEMPLATE: &str = r#"# Rubric configuration.
# Every setting is optional. Remove the leading '#' to change one.

[editor]
# font_family = "Cascadia Mono"
# font_size = 14
# tab_width = 4
# insert_spaces = true
# soft_wrap = false
# show_sidebar = true

# The Markdown preview. open = "editor", "side" or "preview" decides how
# Markdown files open. Images from the web are only loaded when allowed here
# or with the button in the preview.
[preview]
# open = "editor"
# font_size = 15
# scroll_sync = true
# web_images = false

# Language servers start only when listed here (or in a trusted profile).
# [lsp.typescript]
# command = ["typescript-language-server", "--stdio"]
# languages = ["typescript", "tsx", "javascript"]
# install = "npm install -g typescript typescript-language-server"

# Optional AI completion. The key is read from the environment variable
# named in api_key_env and is never stored here.
# [ai]
# enabled = true
# endpoint = "http://localhost:11434/v1/completions"
# model = "qwen2.5-coder:1.5b"
# api_key_env = "RUBRIC_AI_KEY"
# exclude = ["*.secret"]

# [ssh]
# keepalive_secs = 15

# Force a profile for a folder, or "none".
# [profile_overrides]
# "C:/work/app" = "react"
"#;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn empty_and_template_give_defaults() {
		let path = Path::new("config.toml");
		assert_eq!(parse("", path).unwrap(), Config::default());
		assert_eq!(parse(TEMPLATE, path).unwrap(), Config::default());
		assert!(!Config::default().ai.enabled);
		assert!(Config::default().lsp.is_empty());
	}

	#[test]
	fn values_are_read() {
		let config = parse(
			r#"
[editor]
font_family = "Cascadia Mono"
font_size = 15
tab_width = 2

[lsp.typescript]
command = ["typescript-language-server", "--stdio"]
languages = ["typescript", "tsx", "javascript"]

[profile_overrides]
"/home/ş/app" = "react"
"#,
			Path::new("c.toml"),
		)
		.unwrap();
		assert_eq!(config.editor.font_family, "Cascadia Mono");
		assert_eq!(config.editor.font_size, 15.0);
		assert_eq!(config.editor.tab_width, 2);
		assert_eq!(config.lsp["typescript"].languages.len(), 3);
		assert_eq!(config.profile_overrides["/home/ş/app"], "react");
	}

	#[test]
	fn errors_have_line_column_and_reason() {
		let text = "[editor]\nfont_size = 14\ntab_widht = 4\n";
		let err = parse(text, Path::new("c.toml")).unwrap_err();
		assert_eq!(err.line, Some(3));
		assert_eq!(err.column, Some(1));
		assert!(err.message.contains("tab_widht"), "{}", err.message);

		let err = parse("[editor]\nfont_size = \"big\"\n", Path::new("c.toml")).unwrap_err();
		assert_eq!(err.line, Some(2));
		assert!(err.to_string().starts_with("c.toml:2:"), "{err}");

		let err = parse("[editor]\ntab_width = 0\n", Path::new("c.toml")).unwrap_err();
		assert!(err.message.contains("tab_width"));

		let err = parse("[preview]\nopen = \"half\"\n", Path::new("c.toml")).unwrap_err();
		assert_eq!(err.line, Some(2));
		assert!(err.message.contains("side"), "{}", err.message);
		let err = parse("[preview]\nfont_size = 2\n", Path::new("c.toml")).unwrap_err();
		assert!(err.message.contains("preview.font_size"));

		let err = parse("[ai]\nenabled = true\n", Path::new("c.toml")).unwrap_err();
		assert!(err.message.contains("ai.endpoint"));
	}

	#[test]
	fn load_falls_back_to_defaults() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("config.toml");
		let loaded = load(&path);
		assert!(loaded.error.is_none());
		std::fs::write(&path, "[editor\n").unwrap();
		let loaded = load(&path);
		assert_eq!(loaded.config, Config::default());
		assert_eq!(loaded.error.unwrap().line, Some(1));
	}

	#[test]
	fn line_column_counts_characters() {
		assert_eq!(line_column("ab\nçd\n", 0), (1, 1));
		assert_eq!(line_column("ab\nçd\n", 3), (2, 1));
		// After 'ç' (two bytes).
		assert_eq!(line_column("ab\nçd\n", 5), (2, 2));
	}

	#[test]
	fn type_errors_name_the_kind_of_value() {
		let error = parse("[editor]\nfont_size = \"büyük\"\n", Path::new("c.toml")).unwrap_err();
		assert_eq!(error.line, Some(2));
		assert!(
			error.message.contains("expected a number"),
			"{}",
			error.message
		);
		let error = parse("[editor]\ntab_width = 2.5\n", Path::new("c.toml")).unwrap_err();
		assert!(
			error.message.contains("expected a whole number"),
			"{}",
			error.message
		);
	}
}
