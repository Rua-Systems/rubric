//! The recovery folder keeps unsaved changes on the local disk, so they
//! survive a crash of Rubric.
//!
//! Every running Rubric owns one session folder and holds an exclusive lock
//! on its `lock` file. On start, session folders whose lock can be taken
//! belong to an instance that is gone: their entries are offered for restore.
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::location::{Host, Location};

/// One unsaved buffer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
	/// `None` for a buffer that was never saved.
	pub host: Option<String>,
	pub path: Option<String>,
	/// A name for buffers without a path.
	pub title: String,
	/// The unsaved text with `\n` line endings.
	pub text: String,
	/// Seconds since the Unix epoch.
	pub saved_at: u64,
}

impl Entry {
	pub fn location(&self) -> Option<Location> {
		let path = self.path.clone()?;
		let host = match self.host.as_deref() {
			None | Some("") => Host::Local,
			Some(alias) => Host::Ssh(alias.to_string()),
		};
		Some(Location::new(host, path))
	}

	pub fn for_location(location: Option<&Location>, title: &str, text: String) -> Self {
		Self {
			host: location.and_then(|location| match location.host() {
				Host::Local => None,
				Host::Ssh(alias) => Some(alias.clone()),
			}),
			path: location.map(|location| location.path().to_string()),
			title: title.to_string(),
			text,
			saved_at: std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.map(|time| time.as_secs())
				.unwrap_or(0),
		}
	}
}

/// The recovery folder of this running instance.
pub struct Session {
	dir: PathBuf,
	// Held for the life of the instance.
	_lock: File,
}

/// Unsaved buffers left behind by an instance that ended without cleaning up.
#[derive(Debug)]
pub struct Orphan {
	pub dir: PathBuf,
	pub entries: Vec<Entry>,
	lock: File,
}

impl Orphan {
	/// Removes the orphaned session folder.
	pub fn discard(self) -> anyhow::Result<()> {
		drop(self.lock);
		fs::remove_dir_all(&self.dir).with_context(|| format!("removing {}", self.dir.display()))
	}
}

/// The default recovery root: `<local data>/rubric/recovery`.
pub fn default_root() -> Option<PathBuf> {
	dirs::data_local_dir().map(|dir| dir.join(crate::APP_ID).join("recovery"))
}

impl Session {
	/// Creates a new session folder under `root`.
	pub fn start(root: &Path) -> anyhow::Result<Self> {
		fs::create_dir_all(root)?;
		let stamp = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map(|time| time.as_millis())
			.unwrap_or(0);
		let dir = root.join(format!("{stamp}-{}", std::process::id()));
		fs::create_dir_all(&dir)?;
		let lock = File::create(dir.join("lock"))?;
		lock.try_lock()
			.map_err(|err| anyhow::anyhow!("cannot lock the recovery folder: {err}"))?;
		Ok(Self { dir, _lock: lock })
	}

	pub fn dir(&self) -> &Path {
		&self.dir
	}

	/// Stores the unsaved text of a buffer. `key` identifies the buffer for
	/// the life of the instance.
	pub fn store(&self, key: &str, entry: &Entry) -> anyhow::Result<()> {
		let file = self.file_for(key);
		let temp = file.with_extension("tmp");
		let mut out = File::create(&temp)?;
		out.write_all(&serde_json::to_vec(entry)?)?;
		out.sync_all()?;
		drop(out);
		fs::rename(&temp, &file)?;
		Ok(())
	}

	/// Forgets a buffer (it was saved or closed).
	pub fn remove(&self, key: &str) {
		let _ = fs::remove_file(self.file_for(key));
	}

	/// Removes every stored buffer: called on a clean exit while the session
	/// is still shared. The empty folder is removed by the next start.
	pub fn clear(&self) {
		let Ok(read) = fs::read_dir(&self.dir) else {
			return;
		};
		for file in read.flatten() {
			if file.path().extension().is_some_and(|ext| ext == "json") {
				let _ = fs::remove_file(file.path());
			}
		}
	}

	/// Removes the whole session folder: called on a clean exit.
	pub fn finish(self) {
		let dir = self.dir.clone();
		drop(self);
		let _ = fs::remove_dir_all(dir);
	}

	fn file_for(&self, key: &str) -> PathBuf {
		let digest = Sha256::digest(key.as_bytes());
		let name: String = digest[..12]
			.iter()
			.map(|byte| format!("{byte:02x}"))
			.collect();
		self.dir.join(format!("{name}.json"))
	}
}

/// Finds session folders under `root` whose instance is gone. Empty ones are
/// removed on the way.
pub fn find_orphans(root: &Path) -> Vec<Orphan> {
	let Ok(read) = fs::read_dir(root) else {
		return Vec::new();
	};
	let mut orphans = Vec::new();
	for dir in read.flatten() {
		let dir = dir.path();
		if !dir.is_dir() {
			continue;
		}
		let lock = match File::options()
			.create(true)
			.truncate(false)
			.write(true)
			.open(dir.join("lock"))
		{
			Ok(lock) => lock,
			Err(_) => continue,
		};
		if lock.try_lock().is_err() {
			// A running instance owns it.
			continue;
		}
		let mut entries: Vec<Entry> = fs::read_dir(&dir)
			.into_iter()
			.flatten()
			.flatten()
			.filter(|file| file.path().extension().is_some_and(|ext| ext == "json"))
			.filter_map(|file| fs::read(file.path()).ok())
			.filter_map(|bytes| serde_json::from_slice(&bytes).ok())
			.collect();
		if entries.is_empty() {
			drop(lock);
			let _ = fs::remove_dir_all(&dir);
			continue;
		}
		entries.sort_by(|a, b| a.title.cmp(&b.title));
		orphans.push(Orphan { dir, entries, lock });
	}
	orphans
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_live_session_is_not_an_orphan_and_a_dead_one_is() {
		let root = tempfile::tempdir().unwrap();
		let session = Session::start(root.path()).unwrap();
		let location = Location::new(Host::Ssh("box".into()), "/srv/app/ş ü.ts");
		session
			.store(
				"buffer-1",
				&Entry::for_location(Some(&location), "ş ü.ts", "çay\n".into()),
			)
			.unwrap();
		assert!(find_orphans(root.path()).is_empty());

		// The instance dies without cleaning up: the lock is released.
		let dir = session.dir().to_path_buf();
		drop(session);
		assert!(dir.exists());
		let mut orphans = find_orphans(root.path());
		assert_eq!(orphans.len(), 1);
		let orphan = orphans.pop().unwrap();
		assert_eq!(orphan.entries[0].text, "çay\n");
		assert_eq!(orphan.entries[0].location(), Some(location));
		orphan.discard().unwrap();
		assert!(!dir.exists());
	}

	#[test]
	fn removed_entries_and_clean_exit_leave_nothing() {
		let root = tempfile::tempdir().unwrap();
		let session = Session::start(root.path()).unwrap();
		session
			.store("a", &Entry::for_location(None, "untitled", "x".into()))
			.unwrap();
		session.remove("a");
		let dir = session.dir().to_path_buf();
		drop(session);
		// An orphan without entries is cleaned up instead of offered.
		assert!(find_orphans(root.path()).is_empty());
		assert!(!dir.exists());

		let session = Session::start(root.path()).unwrap();
		session
			.store("b", &Entry::for_location(None, "untitled", "y".into()))
			.unwrap();
		let dir = session.dir().to_path_buf();
		session.finish();
		assert!(!dir.exists());
	}
}
