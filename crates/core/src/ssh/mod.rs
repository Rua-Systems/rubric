//! Remote projects over SSH.
//!
//! One connection per host, shared by SFTP (files) and exec channels
//! (search, file lists, language servers and commands). Nothing is installed
//! on the remote machine. When the connection drops, [`SshHost`] reconnects
//! with backoff while the editor keeps every buffer.
pub mod config;
mod host;
mod known_hosts;
mod remote;
mod session;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

pub use config::{HostSettings, SshConfig, SshPaths, Target};
pub use host::{ConnectionState, SshHost};
pub use known_hosts::fingerprint;
pub use remote::SshFs;

use crate::fs::BoxFuture;

/// A password or passphrase. It is wiped from memory when dropped and never
/// printed.
pub struct Secret(String);

impl Secret {
	pub fn new(text: impl Into<String>) -> Self {
		Self(text.into())
	}

	pub fn expose(&self) -> &str {
		&self.0
	}
}

impl Drop for Secret {
	fn drop(&mut self) {
		zeroize::Zeroize::zeroize(&mut self.0);
	}
}

impl fmt::Debug for Secret {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("Secret(***)")
	}
}

/// Something only the user can answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretRequest {
	/// The passphrase of an encrypted key file.
	Passphrase { key: PathBuf },
	/// The account password for `user@host`.
	Password { target: String },
	/// A keyboard-interactive prompt from the server.
	Challenge {
		target: String,
		instructions: String,
		prompt: String,
		echo: bool,
	},
}

/// A host key that is not in `known_hosts` yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyQuestion {
	/// The name the user typed.
	pub host: String,
	/// `host:port` as checked in `known_hosts`.
	pub address: String,
	pub algorithm: String,
	/// `SHA256:...`, as OpenSSH prints it.
	pub fingerprint: String,
}

/// The user's side of a connection: answers to questions only they can
/// answer. The UI implements it with dialogs.
pub trait Prompter: Send + Sync {
	/// Whether to trust an unknown host key. A trusted key is added to
	/// `known_hosts`.
	fn trust_host_key(&self, question: HostKeyQuestion) -> BoxFuture<bool>;

	/// A passphrase, password or challenge answer; `None` cancels.
	fn secret(&self, request: SecretRequest) -> BoxFuture<Option<Secret>>;
}

/// Timing settings for connections.
#[derive(Clone, Debug)]
pub struct SshOptions {
	pub keepalive: Duration,
	pub connect_timeout: Duration,
	/// The first wait before reconnecting; it doubles up to `backoff_max`.
	pub backoff_start: Duration,
	pub backoff_max: Duration,
}

impl Default for SshOptions {
	fn default() -> Self {
		Self {
			keepalive: Duration::from_secs(15),
			connect_timeout: Duration::from_secs(15),
			backoff_start: Duration::from_secs(1),
			backoff_max: Duration::from_secs(30),
		}
	}
}
