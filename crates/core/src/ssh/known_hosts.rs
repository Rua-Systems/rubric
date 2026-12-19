//! Host key checks against the user's `known_hosts` files.
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use russh::keys::{Algorithm, HashAlg, PublicKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyStatus {
	/// The key is recorded for this host.
	Known,
	/// Nothing is recorded for this host.
	Unknown,
	/// A different key is recorded: possibly an attack.
	Changed { file: PathBuf, line: usize },
}

/// `SHA256:...` as OpenSSH prints it.
pub fn fingerprint(key: &PublicKey) -> String {
	key.fingerprint(HashAlg::Sha256).to_string()
}

/// The name `known_hosts` uses for a host and port.
pub fn address(host: &str, port: u16) -> String {
	if port == 22 {
		host.to_string()
	} else {
		format!("[{host}]:{port}")
	}
}

fn recorded(host: &str, port: u16, file: &Path) -> Vec<(usize, PublicKey)> {
	match russh::keys::known_hosts::known_host_keys_path(host, port, file) {
		Ok(keys) => keys,
		Err(err) => {
			log::warn!("cannot read {}: {err}", file.display());
			Vec::new()
		}
	}
}

/// Checks a server's key. A recorded key of the same host that differs, in
/// value or in type, counts as changed.
pub fn check(host: &str, port: u16, key: &PublicKey, files: &[PathBuf]) -> HostKeyStatus {
	let mut first_other = None;
	for file in files {
		for (line, known) in recorded(host, port, file) {
			if known.key_data() == key.key_data() {
				return HostKeyStatus::Known;
			}
			first_other.get_or_insert((file.clone(), line));
		}
	}
	match first_other {
		Some((file, line)) => HostKeyStatus::Changed { file, line },
		None => HostKeyStatus::Unknown,
	}
}

/// The key types recorded for a host, so the client can ask for them first.
pub fn recorded_algorithms(host: &str, port: u16, files: &[PathBuf]) -> Vec<Algorithm> {
	let mut algorithms = Vec::new();
	for file in files {
		for (_, key) in recorded(host, port, file) {
			let algorithm = key.algorithm();
			if !algorithms.contains(&algorithm) {
				algorithms.push(algorithm);
			}
		}
	}
	algorithms
}

/// Adds a trusted key to the first `known_hosts` file, as one plain line
/// (the host name is not hashed).
pub fn learn(host: &str, port: u16, key: &PublicKey, files: &[PathBuf]) -> anyhow::Result<()> {
	use std::io::Write as _;
	let file = files.first().context("no known_hosts file is configured")?;
	if let Some(parent) = file.parent() {
		std::fs::create_dir_all(parent)
			.with_context(|| format!("cannot create {}", parent.display()))?;
	}
	let existing = std::fs::read(file).unwrap_or_default();
	let mut line = String::new();
	if !existing.is_empty() && !existing.ends_with(b"\n") {
		line.push('\n');
	}
	let mut public = key.clone();
	public.set_comment("");
	let encoded = public.to_openssh().context("cannot encode the host key")?;
	line.push_str(&format!("{} {}\n", address(host, port), encoded.trim()));
	std::fs::OpenOptions::new()
		.create(true)
		.append(true)
		.open(file)
		.and_then(|mut out| out.write_all(line.as_bytes()))
		.with_context(|| format!("cannot write {}", file.display()))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ssh::testing::keys;

	#[test]
	fn unknown_then_known_then_changed() {
		let dir = tempfile::tempdir().unwrap();
		let files = vec![dir.path().join("known_hosts")];
		let a = keys::host_a().public_key().clone();
		let b = keys::host_b().public_key().clone();

		assert_eq!(
			check("example.com", 2222, &a, &files),
			HostKeyStatus::Unknown
		);
		learn("example.com", 2222, &a, &files).unwrap();
		let text = std::fs::read_to_string(&files[0]).unwrap();
		assert!(
			text.starts_with("[example.com]:2222 ssh-ed25519 "),
			"{text}"
		);
		assert_eq!(check("example.com", 2222, &a, &files), HostKeyStatus::Known);
		assert_eq!(
			check("example.com", 2222, &b, &files),
			HostKeyStatus::Changed {
				file: files[0].clone(),
				line: 1
			}
		);
		// Another port is another host.
		assert_eq!(check("example.com", 22, &b, &files), HostKeyStatus::Unknown);
		assert_eq!(
			recorded_algorithms("example.com", 2222, &files),
			vec![Algorithm::Ed25519]
		);
		assert!(fingerprint(&a).starts_with("SHA256:"));
	}
}
