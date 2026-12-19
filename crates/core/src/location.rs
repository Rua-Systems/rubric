//! Where a file lives: a host plus a path.
//!
//! Remote paths are always POSIX strings and never go through
//! `std::path::PathBuf`, which would mangle them on Windows. Local paths are
//! stored as strings too and only become `PathBuf` at the local file system
//! boundary.
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The machine that holds a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Host {
	/// This computer.
	Local,
	/// A remote machine reached over SSH, named by an `~/.ssh/config` alias or
	/// a `user@host:port` spec exactly as the user entered it.
	Ssh(String),
}

impl Host {
	pub fn is_local(&self) -> bool {
		matches!(self, Host::Local)
	}

	/// The path flavor used on this host.
	pub fn flavor(&self) -> PathFlavor {
		match self {
			Host::Local => PathFlavor::native(),
			Host::Ssh(_) => PathFlavor::Posix,
		}
	}

	/// A short label for the status bar and titles.
	pub fn label(&self) -> &str {
		match self {
			Host::Local => "local",
			Host::Ssh(name) => name,
		}
	}
}

impl fmt::Display for Host {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Host::Local => f.write_str("local"),
			Host::Ssh(name) => write!(f, "ssh://{name}"),
		}
	}
}

/// How paths are spelled on a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathFlavor {
	/// Forward slashes only, as on Linux and in SFTP.
	Posix,
	/// Backslashes or forward slashes, with drive letters.
	Windows,
}

impl PathFlavor {
	pub fn native() -> Self {
		if cfg!(windows) {
			PathFlavor::Windows
		} else {
			PathFlavor::Posix
		}
	}

	fn is_separator(self, c: char) -> bool {
		match self {
			PathFlavor::Posix => c == '/',
			PathFlavor::Windows => c == '/' || c == '\\',
		}
	}

	fn separator(self) -> char {
		match self {
			PathFlavor::Posix => '/',
			PathFlavor::Windows => '\\',
		}
	}

	/// Joins `name` onto `dir`. `name` is a single component or a relative path
	/// written with forward slashes.
	pub fn join(self, dir: &str, name: &str) -> String {
		let name = match self {
			PathFlavor::Posix => name.to_string(),
			PathFlavor::Windows => name.replace('/', "\\"),
		};
		if dir.is_empty() {
			return name;
		}
		if dir.ends_with(|c| self.is_separator(c)) {
			format!("{dir}{name}")
		} else {
			format!("{dir}{}{name}", self.separator())
		}
	}

	/// The final component of `path`, if any.
	pub fn file_name(self, path: &str) -> Option<&str> {
		let trimmed = path.trim_end_matches(|c| self.is_separator(c));
		let name = trimmed
			.rsplit(|c| self.is_separator(c))
			.next()
			.unwrap_or(trimmed);
		if name.is_empty() || (self == PathFlavor::Windows && name.ends_with(':')) {
			None
		} else {
			Some(name)
		}
	}

	/// The parent directory of `path`, if it has one.
	pub fn parent(self, path: &str) -> Option<String> {
		let trimmed = path.trim_end_matches(|c| self.is_separator(c));
		let index = trimmed.rfind(|c| self.is_separator(c))?;
		let parent = &trimmed[..index];
		if parent.is_empty() {
			// The root itself.
			return Some(trimmed[..index + 1].to_string());
		}
		if self == PathFlavor::Windows && parent.ends_with(':') {
			return Some(trimmed[..index + 1].to_string());
		}
		Some(parent.to_string())
	}

	/// `path` relative to `root`, with forward slashes, if `path` is inside
	/// `root`. Comparison is case insensitive on Windows.
	pub fn relative(self, root: &str, path: &str) -> Option<String> {
		let root = root.trim_end_matches(|c| self.is_separator(c));
		let matches = match self {
			PathFlavor::Posix => path.starts_with(root),
			PathFlavor::Windows => path
				.get(..root.len())
				.is_some_and(|prefix| prefix.eq_ignore_ascii_case(root)),
		};
		if !matches {
			return None;
		}
		let rest = &path[root.len()..];
		if rest.is_empty() {
			return Some(String::new());
		}
		if !rest.starts_with(|c| self.is_separator(c)) {
			return None;
		}
		let rest = rest.trim_start_matches(|c| self.is_separator(c));
		Some(match self {
			PathFlavor::Posix => rest.to_string(),
			PathFlavor::Windows => rest.replace('\\', "/"),
		})
	}

	/// Whether `path` is `ancestor` or below it.
	pub fn starts_with(self, path: &str, ancestor: &str) -> bool {
		self.relative(ancestor, path).is_some()
	}
}

/// A file or folder: a host plus a path in that host's flavor.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Location {
	host: Host,
	path: String,
}

impl Location {
	pub fn new(host: Host, path: impl Into<String>) -> Self {
		Self {
			host,
			path: path.into(),
		}
	}

	/// A local location from a native path.
	pub fn local(path: impl AsRef<Path>) -> Self {
		Self::new(Host::Local, path.as_ref().to_string_lossy().into_owned())
	}

	pub fn host(&self) -> &Host {
		&self.host
	}

	pub fn path(&self) -> &str {
		&self.path
	}

	pub fn flavor(&self) -> PathFlavor {
		self.host.flavor()
	}

	pub fn join(&self, name: &str) -> Location {
		Location::new(self.host.clone(), self.flavor().join(&self.path, name))
	}

	pub fn file_name(&self) -> Option<&str> {
		self.flavor().file_name(&self.path)
	}

	pub fn parent(&self) -> Option<Location> {
		self.flavor()
			.parent(&self.path)
			.map(|parent| Location::new(self.host.clone(), parent))
	}

	/// The extension of the file name, lowercased, without the dot.
	pub fn extension(&self) -> Option<String> {
		let name = self.file_name()?;
		let (stem, ext) = name.rsplit_once('.')?;
		if stem.is_empty() {
			return None;
		}
		Some(ext.to_ascii_lowercase())
	}

	/// This location relative to `root`, with forward slashes.
	pub fn relative_to(&self, root: &Location) -> Option<String> {
		if self.host != root.host {
			return None;
		}
		self.flavor().relative(&root.path, &self.path)
	}

	pub fn starts_with(&self, ancestor: &Location) -> bool {
		self.relative_to(ancestor).is_some()
	}
}

impl fmt::Display for Location {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match &self.host {
			Host::Local => f.write_str(&self.path),
			Host::Ssh(name) => write!(f, "{name}:{}", self.path),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn posix_paths_keep_forward_slashes_on_every_os() {
		let root = Location::new(Host::Ssh("web".into()), "/srv/my app");
		let file = root.join("src/şehir.ts");
		assert_eq!(file.path(), "/srv/my app/src/şehir.ts");
		assert_eq!(file.file_name(), Some("şehir.ts"));
		assert_eq!(file.extension().as_deref(), Some("ts"));
		assert_eq!(file.parent().unwrap().path(), "/srv/my app/src");
		assert_eq!(file.relative_to(&root).as_deref(), Some("src/şehir.ts"));
		assert_eq!(file.to_string(), "web:/srv/my app/src/şehir.ts");
	}

	#[test]
	fn posix_root_and_edges() {
		let f = PathFlavor::Posix;
		assert_eq!(f.parent("/etc"), Some("/".into()));
		assert_eq!(f.parent("/"), None);
		assert_eq!(f.file_name("/"), None);
		assert_eq!(f.join("/", "etc"), "/etc");
		assert_eq!(f.relative("/srv/app", "/srv/application"), None);
		assert_eq!(f.relative("/srv/app/", "/srv/app"), Some(String::new()));
	}

	#[test]
	fn windows_paths() {
		let f = PathFlavor::Windows;
		assert_eq!(f.join("C:\\dev", "a/b.rs"), "C:\\dev\\a\\b.rs");
		assert_eq!(f.parent("C:\\dev\\a.rs"), Some("C:\\dev".into()));
		assert_eq!(f.parent("C:\\dev"), Some("C:\\".into()));
		assert_eq!(f.file_name("C:\\"), None);
		assert_eq!(
			f.relative("c:\\Dev", "C:\\dev\\x\\y.rs"),
			Some("x/y.rs".into())
		);
	}

	#[test]
	fn hidden_files_have_no_extension() {
		let loc = Location::new(Host::Ssh("h".into()), "/home/u/.bashrc");
		assert_eq!(loc.extension(), None);
		let env = Location::new(Host::Ssh("h".into()), "/home/u/.env.local");
		assert_eq!(env.extension().as_deref(), Some("local"));
	}

	#[test]
	fn different_hosts_are_never_related() {
		let a = Location::new(Host::Local, "/srv");
		let b = Location::new(Host::Ssh("x".into()), "/srv/a");
		assert!(!b.starts_with(&a));
	}
}
