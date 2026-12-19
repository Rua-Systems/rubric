//! The file system interface. The rest of the app never knows whether a file
//! is local or remote: it holds an `Arc<dyn FileSystem>` for a host and passes
//! paths in that host's flavor.
//!
//! Every operation is async and runs on the shared runtime, never on the UI
//! thread.
mod local;
pub mod process;

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub use local::{LocalFs, local_program_exists, sort_entries};
pub use process::{CommandSpec, Process, ProcessControl};

use crate::location::PathFlavor;
use crate::search::{SearchMatch, SearchQuery};

/// A boxed future that can be awaited from any executor.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'static>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
	pub is_dir: bool,
	pub is_file: bool,
	/// The path itself is a symbolic link (the other fields describe the
	/// target).
	pub is_symlink: bool,
	pub len: u64,
	/// Modification time in nanoseconds since the Unix epoch.
	pub modified_ns: Option<i128>,
	/// Unix permission bits, when the host has them.
	pub mode: Option<u32>,
	pub readonly: bool,
}

pub fn system_time_ns(time: SystemTime) -> i128 {
	match time.duration_since(UNIX_EPOCH) {
		Ok(after) => after.as_nanos() as i128,
		Err(before) => -(before.duration().as_nanos() as i128),
	}
}

pub fn ns_to_system_time(ns: i128) -> SystemTime {
	if ns >= 0 {
		UNIX_EPOCH + Duration::from_nanos(ns as u64)
	} else {
		UNIX_EPOCH - Duration::from_nanos((-ns) as u64)
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
	pub name: String,
	pub path: String,
	/// A folder, or a symbolic link to one.
	pub is_dir: bool,
	pub is_symlink: bool,
}

/// What a successful atomic write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteOutcome {
	/// Metadata of the file after the write.
	pub metadata: Metadata,
	/// The file was written in place instead of through a temporary file and
	/// a rename (for example to keep hard links), so a crash during the write
	/// could have left it incomplete.
	pub in_place: bool,
}

/// One file system: the local disk, or one SSH host.
pub trait FileSystem: Send + Sync {
	/// The path flavor of this file system.
	fn flavor(&self) -> PathFlavor;

	/// The entries of a folder, folders first, then by name.
	fn list(&self, dir: &str) -> BoxFuture<Vec<DirEntry>>;

	/// Metadata, following symbolic links. Fails if the path does not exist.
	fn stat(&self, path: &str) -> BoxFuture<Metadata>;

	/// Whether the path exists.
	fn exists(&self, path: &str) -> BoxFuture<bool>;

	fn read(&self, path: &str) -> BoxFuture<Vec<u8>>;

	/// Replaces the file's contents through a temporary file and a rename
	/// where possible. Symbolic links are followed (the link stays a link),
	/// and the permissions of an existing file are kept. A missing file is
	/// created.
	fn write(&self, path: &str, data: Vec<u8>) -> BoxFuture<WriteOutcome>;

	/// Renames a file or folder. Fails if `to` exists.
	fn rename(&self, from: &str, to: &str) -> BoxFuture<()>;

	/// Creates an empty file. Fails if it exists.
	fn create_file(&self, path: &str) -> BoxFuture<()>;

	/// Creates a folder. Fails if it exists.
	fn create_dir(&self, path: &str) -> BoxFuture<()>;

	/// Deletes a file or folder. Local files go to the system trash; remote
	/// ones are removed for good.
	fn delete(&self, path: &str) -> BoxFuture<()>;

	/// Whether `delete` moves to a trash that can be restored from.
	fn deletes_to_trash(&self) -> bool;

	/// Searches file contents under `root`, respecting `.gitignore`.
	fn search(&self, root: &str, query: SearchQuery) -> BoxFuture<Vec<SearchMatch>>;

	/// Paths of files under `root` relative to it, with forward slashes,
	/// respecting `.gitignore`, at most `limit`.
	fn files(&self, root: &str, limit: usize) -> BoxFuture<Vec<String>>;

	/// Starts a process on the machine that holds the files.
	fn spawn(&self, command: CommandSpec) -> BoxFuture<Process>;

	/// The user's home folder on this host.
	fn home_dir(&self) -> BoxFuture<String>;
}
