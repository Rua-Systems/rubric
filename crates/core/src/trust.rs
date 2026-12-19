//! Trusted folders. Opening a folder never runs code from it: what a
//! profile would run there (language servers, the formatter, named
//! commands, tools in the project's `node_modules`) waits until the user
//! trusts the folder.
//!
//! Trust is stored outside the project, per host and path, with a
//! fingerprint of the exact commands the user saw. When they change, the
//! folder is no longer trusted and the user is asked again.
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::location::{Host, Location};

pub const FILE_NAME: &str = "trust.toml";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrustFile {
	#[serde(default)]
	folder: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
	/// `local` or the SSH host name.
	host: String,
	path: String,
	fingerprint: String,
}

/// The fingerprint of the lines shown in the trust prompt.
pub fn fingerprint(lines: &[String]) -> String {
	let mut hasher = Sha256::new();
	for line in lines {
		hasher.update(line.as_bytes());
		hasher.update(b"\n");
	}
	hasher
		.finalize()
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect()
}

fn host_key(host: &Host) -> String {
	match host {
		Host::Local => "local".into(),
		Host::Ssh(alias) => format!("ssh:{alias}"),
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustState {
	Trusted,
	/// Trusted before, but the commands have changed since.
	Changed,
	Untrusted,
}

#[derive(Debug, Default)]
pub struct TrustStore {
	path: Option<PathBuf>,
	file: TrustFile,
}

impl TrustStore {
	/// A store that is never saved, for tests.
	pub fn in_memory() -> Self {
		Self::default()
	}

	/// Loads the store; a missing or broken file means nothing is trusted.
	pub fn load(path: &Path) -> Self {
		let file = std::fs::read_to_string(path)
			.ok()
			.and_then(|text| {
				toml::from_str(&text)
					.map_err(|err| log::warn!("{} is broken and is ignored: {err}", path.display()))
					.ok()
			})
			.unwrap_or_default();
		Self {
			path: Some(path.to_path_buf()),
			file,
		}
	}

	pub fn state(&self, folder: &Location, fingerprint: &str) -> TrustState {
		let host = host_key(folder.host());
		match self
			.file
			.folder
			.iter()
			.find(|entry| entry.host == host && same_path(folder, &entry.path))
		{
			Some(entry) if entry.fingerprint == fingerprint => TrustState::Trusted,
			Some(_) => TrustState::Changed,
			None => TrustState::Untrusted,
		}
	}

	pub fn trust(&mut self, folder: &Location, fingerprint: &str) -> anyhow::Result<()> {
		let host = host_key(folder.host());
		self.file
			.folder
			.retain(|entry| !(entry.host == host && same_path(folder, &entry.path)));
		self.file.folder.push(Entry {
			host,
			path: folder.path().to_string(),
			fingerprint: fingerprint.to_string(),
		});
		self.save()
	}

	pub fn revoke(&mut self, folder: &Location) -> anyhow::Result<()> {
		let host = host_key(folder.host());
		self.file
			.folder
			.retain(|entry| !(entry.host == host && same_path(folder, &entry.path)));
		self.save()
	}

	fn save(&self) -> anyhow::Result<()> {
		let Some(path) = &self.path else {
			return Ok(());
		};
		if let Some(parent) = path.parent() {
			std::fs::create_dir_all(parent)?;
		}
		let text = format!(
			"# Folders trusted to run their profile's commands. Written by {}.\n{}",
			crate::APP_NAME,
			toml::to_string(&self.file)?
		);
		let temp = path.with_extension("toml.tmp");
		std::fs::write(&temp, text).with_context(|| format!("cannot write {}", temp.display()))?;
		std::fs::rename(&temp, path).with_context(|| format!("cannot write {}", path.display()))
	}
}

fn same_path(folder: &Location, path: &str) -> bool {
	if folder.host().is_local() && cfg!(windows) {
		folder.path().eq_ignore_ascii_case(path)
	} else {
		folder.path() == path
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn trust_is_kept_per_host_and_path_and_lost_when_commands_change() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join(FILE_NAME);
		let local = Location::new(
			Host::Local,
			if cfg!(windows) {
				r"C:\work\app"
			} else {
				"/work/app"
			},
		);
		let remote = Location::new(Host::Ssh("box".into()), "/work/app");
		let lines = vec!["Command \"npm run dev\": npm run dev".to_string()];
		let print = fingerprint(&lines);

		let mut store = TrustStore::load(&path);
		assert_eq!(store.state(&local, &print), TrustState::Untrusted);
		store.trust(&local, &print).unwrap();

		let store = TrustStore::load(&path);
		assert_eq!(store.state(&local, &print), TrustState::Trusted);
		assert_eq!(
			store.state(&remote, &print),
			TrustState::Untrusted,
			"per host"
		);
		let changed = fingerprint(&["Command \"npm run dev\": rm -rf /".to_string()]);
		assert_eq!(store.state(&local, &changed), TrustState::Changed);
	}
}
