//! Processes started on the machine that holds the files.
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};

use super::BoxFuture;

/// A command to run. Arguments are passed as a list and are never joined
/// into a shell string by the caller; remote implementations quote them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandSpec {
	pub program: String,
	pub args: Vec<String>,
	/// Working folder, in the host's path flavor.
	pub cwd: Option<String>,
	/// Extra environment variables.
	pub env: Vec<(String, String)>,
	/// Extra folders to search for `program`, before `PATH` (for example a
	/// project's `node_modules/.bin`).
	pub extra_path: Vec<String>,
}

impl CommandSpec {
	pub fn new(program: impl Into<String>) -> Self {
		Self {
			program: program.into(),
			..Default::default()
		}
	}

	pub fn arg(mut self, arg: impl Into<String>) -> Self {
		self.args.push(arg.into());
		self
	}

	pub fn args<I, S>(mut self, args: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.args.extend(args.into_iter().map(Into::into));
		self
	}

	pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
		self.cwd = Some(cwd.into());
		self
	}
}

/// Stops and awaits a process.
pub trait ProcessControl: Send + Sync {
	/// Ends the process and every process it started.
	fn kill_tree(&self) -> BoxFuture<()>;
	/// Waits for the process to exit and returns its exit code, if any.
	fn wait(&self) -> BoxFuture<Option<i32>>;
}

pub type Reader = Pin<Box<dyn AsyncRead + Send>>;
pub type Writer = Pin<Box<dyn AsyncWrite + Send>>;

/// A running process with piped standard streams.
pub struct Process {
	pub stdin: Option<Writer>,
	pub stdout: Option<Reader>,
	pub stderr: Option<Reader>,
	pub control: Box<dyn ProcessControl>,
}

/// Quotes one argument for a POSIX shell (`sh`, `bash`, `zsh`).
pub fn shell_quote(arg: &str) -> String {
	if !arg.is_empty()
		&& arg
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b))
	{
		return arg.to_string();
	}
	format!("'{}'", arg.replace('\'', "'\\''"))
}

/// A POSIX shell command line that runs `spec` (with `cd`, environment and
/// extra `PATH` entries).
pub fn posix_command_line(spec: &CommandSpec) -> String {
	let mut line = String::new();
	if let Some(cwd) = &spec.cwd {
		line.push_str("cd ");
		line.push_str(&shell_quote(cwd));
		line.push_str(" && ");
	}
	if !spec.extra_path.is_empty() {
		let dirs = spec
			.extra_path
			.iter()
			.map(|dir| shell_quote(dir))
			.collect::<Vec<_>>()
			.join(":");
		line.push_str(&format!("PATH={dirs}:\"$PATH\" "));
	}
	for (key, value) in &spec.env {
		line.push_str(&format!("{key}={} ", shell_quote(value)));
	}
	line.push_str("exec ");
	line.push_str(&shell_quote(&spec.program));
	for arg in &spec.args {
		line.push(' ');
		line.push_str(&shell_quote(arg));
	}
	line
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn quoting_survives_spaces_quotes_and_turkish() {
		assert_eq!(shell_quote("plain-arg_1.ts"), "plain-arg_1.ts");
		assert_eq!(shell_quote(""), "''");
		assert_eq!(shell_quote("my file"), "'my file'");
		assert_eq!(shell_quote("it's"), "'it'\\''s'");
		assert_eq!(shell_quote("şehir$(rm -rf)"), "'şehir$(rm -rf)'");
	}

	#[test]
	fn command_line_has_cd_env_and_exec() {
		let spec = CommandSpec {
			program: "npm".into(),
			args: vec!["run".into(), "dev server".into()],
			cwd: Some("/srv/my app".into()),
			env: vec![("NODE_ENV".into(), "development".into())],
			extra_path: vec!["/srv/my app/node_modules/.bin".into()],
		};
		assert_eq!(
			posix_command_line(&spec),
			"cd '/srv/my app' && PATH='/srv/my app/node_modules/.bin':\"$PATH\" \
			 NODE_ENV=development exec npm run 'dev server'"
		);
	}
}
