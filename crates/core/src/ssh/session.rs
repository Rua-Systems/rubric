//! One live SSH connection: handshake, host key check, authentication, the
//! SFTP session and helpers for exec channels.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail};
use parking_lot::Mutex;
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, MethodKind, MethodSet};
use russh_sftp::client::SftpSession;
use tokio::sync::Notify;

use super::known_hosts::{self, HostKeyStatus};
use super::{HostKeyQuestion, HostSettings, Prompter, SecretRequest, SshOptions};
use crate::fs::process::shell_quote;

/// Decrypted keys, kept in memory for the life of a host so a reconnect needs
/// no passphrase. Passphrases themselves are never kept.
pub(crate) type KeyCache = Arc<Mutex<HashMap<PathBuf, Arc<PrivateKey>>>>;

/// The SSH client side of one hop.
pub(crate) struct Client {
	host: String,
	label: String,
	port: u16,
	known_hosts: Vec<PathBuf>,
	prompter: Arc<dyn Prompter>,
	/// Why the host key was refused, for the error message.
	problem: Arc<Mutex<Option<String>>>,
	/// Signalled when the connection ends.
	lost: Arc<Notify>,
}

impl client::Handler for Client {
	type Error = russh::Error;

	async fn check_server_key(
		&mut self,
		key: &PublicKeyOrCertificate,
	) -> Result<bool, Self::Error> {
		let key: PublicKey = match key {
			PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
			PublicKeyOrCertificate::Certificate(_) => {
				*self.problem.lock() = Some(format!(
					"{} presented a host certificate, which Rubric does not support.",
					self.label
				));
				return Ok(false);
			}
		};
		match known_hosts::check(&self.host, self.port, &key, &self.known_hosts) {
			HostKeyStatus::Known => Ok(true),
			HostKeyStatus::Changed { file, line } => {
				*self.problem.lock() = Some(format!(
					"The host key of {} has changed (it no longer matches line {line} of {}). \
					 This can mean someone is intercepting the connection. Rubric will not \
					 connect. If the server was reinstalled, remove that line and try again.",
					known_hosts::address(&self.host, self.port),
					file.display()
				));
				Ok(false)
			}
			HostKeyStatus::Unknown => {
				let question = HostKeyQuestion {
					host: self.label.clone(),
					address: known_hosts::address(&self.host, self.port),
					algorithm: key.algorithm().to_string(),
					fingerprint: known_hosts::fingerprint(&key),
				};
				let trusted = self
					.prompter
					.trust_host_key(question)
					.await
					.unwrap_or(false);
				if !trusted {
					*self.problem.lock() =
						Some(format!("The host key of {} was not trusted.", self.label));
					return Ok(false);
				}
				if let Err(err) = known_hosts::learn(&self.host, self.port, &key, &self.known_hosts)
				{
					log::warn!("{err:#}");
				}
				Ok(true)
			}
		}
	}

	async fn disconnected(
		&mut self,
		reason: client::DisconnectReason<Self::Error>,
	) -> Result<(), Self::Error> {
		log::info!("SSH connection to {} ended: {reason:?}", self.label);
		self.lost.notify_waiters();
		match reason {
			client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
			client::DisconnectReason::Error(err) => Err(err),
		}
	}
}

/// A connected, authenticated host with an SFTP session.
pub(crate) struct Live {
	pub handle: client::Handle<Client>,
	/// Connections to jump hosts, kept open while this one lives.
	_jumps: Vec<client::Handle<Client>>,
	pub sftp: SftpSession,
	pub home: String,
	/// Variables from the user's login shell, applied to every command.
	pub env: Vec<(String, String)>,
	pub lost: Arc<Notify>,
}

impl Live {
	pub fn is_closed(&self) -> bool {
		self.handle.is_closed()
	}
}

fn client_config(hop: &HostSettings, options: &SshOptions) -> Arc<client::Config> {
	let mut preferred = russh::Preferred::default();
	// Ask for the key types already recorded for this host first, as OpenSSH
	// does, so a host with several keys presents the known one.
	let known = known_hosts::recorded_algorithms(&hop.host_name, hop.port, &hop.known_hosts);
	if !known.is_empty() {
		let mut ordered: Vec<_> = preferred
			.key
			.iter()
			.filter(|algorithm| known.contains(algorithm))
			.cloned()
			.collect();
		ordered.extend(
			preferred
				.key
				.iter()
				.filter(|algorithm| !known.contains(algorithm))
				.cloned(),
		);
		preferred.key = ordered.into();
	}
	Arc::new(client::Config {
		keepalive_interval: Some(options.keepalive),
		keepalive_max: 3,
		inactivity_timeout: None,
		preferred,
		..Default::default()
	})
}

/// Connects through any jump hosts, checks host keys and authenticates.
pub(crate) async fn connect(
	settings: &HostSettings,
	prompter: Arc<dyn Prompter>,
	options: &SshOptions,
	keys: &KeyCache,
) -> anyhow::Result<Live> {
	let lost = Arc::new(Notify::new());
	let mut jumps = Vec::new();
	let mut previous: Option<client::Handle<Client>> = None;
	let hops: Vec<&HostSettings> = settings
		.proxy_jump
		.iter()
		.chain(std::iter::once(settings))
		.collect();
	for hop in hops {
		let problem = Arc::new(Mutex::new(None));
		let handler = Client {
			host: hop.host_name.clone(),
			label: hop.label.clone(),
			port: hop.port,
			known_hosts: hop.known_hosts.clone(),
			prompter: prompter.clone(),
			problem: problem.clone(),
			lost: lost.clone(),
		};
		let config = client_config(hop, options);
		let result = match previous.take() {
			None => {
				let address = (hop.host_name.as_str(), hop.port);
				let stream = tokio::time::timeout(
					options.connect_timeout,
					tokio::net::TcpStream::connect(address),
				)
				.await
				.map_err(|_| anyhow!("Connecting to {} timed out.", hop.describe()))?
				.with_context(|| format!("Cannot reach {}", hop.describe()))?;
				let _ = stream.set_nodelay(true);
				client::connect_stream(config, stream, handler).await
			}
			Some(jump) => {
				let channel = jump
					.channel_open_direct_tcpip(
						hop.host_name.clone(),
						hop.port as u32,
						"127.0.0.1",
						0,
					)
					.await
					.with_context(|| format!("The jump host cannot reach {}", hop.describe()))?;
				jumps.push(jump);
				client::connect_stream(config, channel.into_stream(), handler).await
			}
		};
		let mut handle = match result {
			Ok(handle) => handle,
			Err(err) => {
				if let Some(problem) = problem.lock().take() {
					bail!(problem);
				}
				return Err(anyhow!(err))
					.with_context(|| format!("SSH handshake with {} failed", hop.describe()));
			}
		};
		authenticate(&mut handle, hop, prompter.as_ref(), keys).await?;
		previous = Some(handle);
	}
	let handle = previous.context("no host to connect to")?;

	let channel = handle
		.channel_open_session()
		.await
		.context("cannot open a channel")?;
	channel
		.request_subsystem(true, "sftp")
		.await
		.context("the server has no SFTP subsystem")?;
	let sftp = SftpSession::new(channel.into_stream())
		.await
		.context("cannot start SFTP")?;
	let home = sftp
		.canonicalize(".")
		.await
		.context("cannot find the remote home folder")?;
	let env = match login_environment(&handle).await {
		Ok(env) => env,
		Err(err) => {
			log::warn!(
				"cannot read the login environment of {}: {err:#}",
				settings.label
			);
			Vec::new()
		}
	};
	Ok(Live {
		handle,
		_jumps: jumps,
		sftp,
		home,
		env,
		lost,
	})
}

fn allows(methods: &Option<MethodSet>, kind: MethodKind) -> bool {
	methods
		.as_ref()
		.is_none_or(|methods| methods.contains(&kind))
}

type Agent = russh::keys::agent::client::AgentClient<
	Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin + 'static>,
>;

async fn connect_agent() -> Option<Agent> {
	#[cfg(windows)]
	{
		match russh::keys::agent::client::AgentClient::connect_named_pipe(
			r"\\.\pipe\openssh-ssh-agent",
		)
		.await
		{
			Ok(agent) => Some(agent.dynamic()),
			Err(err) => {
				log::info!("no SSH agent: {err}");
				None
			}
		}
	}
	#[cfg(unix)]
	{
		match russh::keys::agent::client::AgentClient::connect_env().await {
			Ok(agent) => Some(agent.dynamic()),
			Err(err) => {
				log::info!("no SSH agent: {err}");
				None
			}
		}
	}
}

/// Reads a key file, asking for its passphrase when it is encrypted.
/// `Ok(None)` means the user cancelled or gave up.
async fn load_key(
	path: &Path,
	prompter: &dyn Prompter,
	keys: &KeyCache,
) -> anyhow::Result<Option<Arc<PrivateKey>>> {
	if let Some(key) = keys.lock().get(path) {
		return Ok(Some(key.clone()));
	}
	let text = tokio::fs::read_to_string(path)
		.await
		.with_context(|| format!("cannot read {}", path.display()))?;
	let key = match russh::keys::decode_secret_key(&text, None) {
		Ok(key) => key,
		Err(russh::keys::Error::KeyIsEncrypted) => {
			let mut decoded = None;
			for _ in 0..3 {
				let Some(passphrase) = prompter
					.secret(SecretRequest::Passphrase {
						key: path.to_path_buf(),
					})
					.await?
				else {
					return Ok(None);
				};
				if let Ok(key) = russh::keys::decode_secret_key(&text, Some(passphrase.expose())) {
					decoded = Some(key);
					break;
				}
			}
			match decoded {
				Some(key) => key,
				None => return Ok(None),
			}
		}
		Err(err) => {
			log::warn!("skipping key {}: {err}", path.display());
			return Ok(None);
		}
	};
	let key = Arc::new(key);
	keys.lock().insert(path.to_path_buf(), key.clone());
	Ok(Some(key))
}

/// Public keys next to the identity files, for `IdentitiesOnly` with an agent.
fn identity_public_keys(files: &[PathBuf]) -> Vec<PublicKey> {
	files
		.iter()
		.filter_map(|path| {
			let mut public = path.clone().into_os_string();
			public.push(".pub");
			let text = std::fs::read_to_string(PathBuf::from(public)).ok()?;
			PublicKey::from_openssh(text.trim()).ok()
		})
		.collect()
}

async fn authenticate(
	handle: &mut client::Handle<Client>,
	hop: &HostSettings,
	prompter: &dyn Prompter,
	keys: &KeyCache,
) -> anyhow::Result<()> {
	let user = hop.user.clone();
	let target = hop.describe();
	let mut methods: Option<MethodSet> = None;
	if let Ok(result) = handle.authenticate_none(&user).await {
		match result {
			AuthResult::Success => return Ok(()),
			AuthResult::Failure {
				remaining_methods, ..
			} => methods = Some(remaining_methods),
		}
	}
	let rsa_hash = handle
		.best_supported_rsa_hash()
		.await
		.ok()
		.flatten()
		.flatten();
	let hash_for = |key: &PublicKey| key.algorithm().is_rsa().then_some(rsa_hash).flatten();
	let mut tried: Vec<String> = Vec::new();

	if allows(&methods, MethodKind::PublicKey) {
		// The agent first, as OpenSSH does.
		if hop.use_agent
			&& let Some(mut agent) = connect_agent().await
		{
			let only = hop
				.identities_only
				.then(|| identity_public_keys(&hop.identity_files));
			if let Ok(identities) = agent.request_identities().await {
				for identity in identities {
					let AgentIdentity::PublicKey { key, .. } = identity else {
						continue;
					};
					if only.as_ref().is_some_and(|only| {
						!only
							.iter()
							.any(|allowed| allowed.key_data() == key.key_data())
					}) {
						continue;
					}
					let hash = hash_for(&key);
					match handle
						.authenticate_publickey_with(&user, key, hash, &mut agent)
						.await
					{
						Ok(AuthResult::Success) => return Ok(()),
						Ok(AuthResult::Failure {
							remaining_methods, ..
						}) => methods = Some(remaining_methods),
						Err(err) => log::info!("agent key refused: {err}"),
					}
				}
				tried.push("the SSH agent".into());
			}
		}
		for path in &hop.identity_files {
			let Some(key) = load_key(path, prompter, keys).await? else {
				continue;
			};
			let hash = hash_for(key.public_key());
			let result = handle
				.authenticate_publickey(&user, PrivateKeyWithHashAlg::new(key, hash))
				.await
				.context("public key authentication failed")?;
			match result {
				AuthResult::Success => return Ok(()),
				AuthResult::Failure {
					remaining_methods, ..
				} => methods = Some(remaining_methods),
			}
			tried.push(format!(
				"the key {}",
				path.file_name()
					.map(|name| name.to_string_lossy())
					.unwrap_or_default()
			));
		}
	}

	if allows(&methods, MethodKind::KeyboardInteractive) {
		let mut response = handle
			.authenticate_keyboard_interactive_start(&user, None)
			.await
			.context("keyboard-interactive authentication failed")?;
		for _ in 0..6 {
			match response {
				KeyboardInteractiveAuthResponse::Success => return Ok(()),
				KeyboardInteractiveAuthResponse::Failure {
					remaining_methods, ..
				} => {
					methods = Some(remaining_methods);
					break;
				}
				KeyboardInteractiveAuthResponse::InfoRequest {
					instructions,
					prompts,
					..
				} => {
					let mut answers = Vec::with_capacity(prompts.len());
					for prompt in prompts {
						let request = SecretRequest::Challenge {
							target: target.clone(),
							instructions: instructions.clone(),
							prompt: prompt.prompt,
							echo: prompt.echo,
						};
						let Some(answer) = prompter.secret(request).await? else {
							bail!("Login to {target} was cancelled.");
						};
						answers.push(answer.expose().to_string());
					}
					response = handle
						.authenticate_keyboard_interactive_respond(answers)
						.await
						.context("keyboard-interactive authentication failed")?;
				}
			}
		}
		tried.push("keyboard-interactive".into());
	}

	if allows(&methods, MethodKind::Password) {
		for _ in 0..3 {
			let Some(password) = prompter
				.secret(SecretRequest::Password {
					target: target.clone(),
				})
				.await?
			else {
				bail!("Login to {target} was cancelled.");
			};
			let result = handle
				.authenticate_password(&user, password.expose())
				.await
				.context("password authentication failed")?;
			drop(password);
			match result {
				AuthResult::Success => return Ok(()),
				AuthResult::Failure {
					remaining_methods, ..
				} => {
					if !remaining_methods.contains(&MethodKind::Password) {
						break;
					}
				}
			}
		}
		tried.push("a password".into());
	}

	if tried.is_empty() {
		bail!("{target} offers no login method Rubric supports.");
	}
	bail!("{target} did not accept {}.", tried.join(", "))
}

/// The output of a command run to completion.
pub(crate) struct Output {
	pub status: Option<u32>,
	pub stdout: Vec<u8>,
	pub stderr: Vec<u8>,
	/// Output stopped at the limit.
	pub truncated: bool,
}

/// Runs a command and collects its output, keeping at most `limit` bytes of
/// stdout.
pub(crate) async fn exec_capture(
	handle: &client::Handle<Client>,
	command: &str,
	limit: usize,
) -> anyhow::Result<Output> {
	let mut channel = handle
		.channel_open_session()
		.await
		.context("cannot open a channel")?;
	channel
		.exec(true, command)
		.await
		.context("cannot run a command")?;
	let mut output = Output {
		status: None,
		stdout: Vec::new(),
		stderr: Vec::new(),
		truncated: false,
	};
	while let Some(message) = channel.wait().await {
		match message {
			ChannelMsg::Data { data } => {
				let room = limit.saturating_sub(output.stdout.len());
				output
					.stdout
					.extend_from_slice(&data[..data.len().min(room)]);
				if data.len() > room {
					output.truncated = true;
					let _ = channel.close().await;
					break;
				}
			}
			ChannelMsg::ExtendedData { data, .. } => {
				if output.stderr.len() < 64 * 1024 {
					output.stderr.extend_from_slice(&data);
				}
			}
			ChannelMsg::ExitStatus { exit_status } => output.status = Some(exit_status),
			ChannelMsg::Close => break,
			_ => {}
		}
	}
	Ok(output)
}

/// Wraps a POSIX shell script so it runs the same whatever the user's login
/// shell is.
pub(crate) fn sh(script: &str) -> String {
	format!("sh -c {}", shell_quote(script))
}

const ENV_BEGIN: &str = "__RUBRIC_ENV_BEGIN__";
const ENV_END: &str = "__RUBRIC_ENV_END__";

/// Variables copied from the login environment: the search path and what
/// version managers need.
fn keep_variable(name: &str) -> bool {
	const NAMES: &[&str] = &[
		"PATH",
		"LANG",
		"GOPATH",
		"GOROOT",
		"CARGO_HOME",
		"RUSTUP_HOME",
		"JAVA_HOME",
		"VIRTUAL_ENV",
		"N_PREFIX",
		"PROTO_HOME",
	];
	const PREFIXES: &[&str] = &[
		"LC_", "NVM_", "VOLTA_", "ASDF_", "FNM_", "PNPM_", "NODE_", "NPM_", "BUN_", "DENO_",
		"PYENV_", "RBENV_", "SDKMAN_", "MISE_", "CONDA_",
	];
	NAMES.contains(&name) || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

pub(crate) fn parse_environment(text: &str) -> Vec<(String, String)> {
	let Some(start) = text.find(ENV_BEGIN) else {
		return Vec::new();
	};
	let body = &text[start + ENV_BEGIN.len()..];
	let body = body.split(ENV_END).next().unwrap_or("");
	let mut vars: Vec<(String, String)> = Vec::new();
	for line in body.lines() {
		let is_assignment = line.split_once('=').is_some_and(|(name, _)| {
			!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
		});
		if is_assignment {
			let (name, value) = line.split_once('=').unwrap_or_default();
			vars.push((name.to_string(), value.to_string()));
		} else if let Some((_, value)) = vars.last_mut() {
			// A value with a newline in it.
			value.push('\n');
			value.push_str(line);
		}
	}
	vars.retain(|(name, _)| keep_variable(name));
	vars
}

/// Reads the environment of an interactive login shell once, so commands
/// find tools installed by version managers (which `ssh host command` does
/// not load).
async fn login_environment(
	handle: &client::Handle<Client>,
) -> anyhow::Result<Vec<(String, String)>> {
	let inner = format!("echo {ENV_BEGIN}; env; echo {ENV_END}");
	for flags in ["-i -l", "-l"] {
		let script = format!(
			"exec \"${{SHELL:-/bin/sh}}\" {flags} -c {} </dev/null",
			shell_quote(&inner)
		);
		let output = tokio::time::timeout(
			std::time::Duration::from_secs(10),
			exec_capture(handle, &sh(&script), 1024 * 1024),
		)
		.await;
		if let Ok(Ok(output)) = output {
			let vars = parse_environment(&String::from_utf8_lossy(&output.stdout));
			if vars.iter().any(|(name, _)| name == "PATH") {
				return Ok(vars);
			}
		}
	}
	bail!("the login shell printed no environment")
}

/// `export NAME='value' ...; ` for the login environment.
pub(crate) fn export_prefix(env: &[(String, String)]) -> String {
	if env.is_empty() {
		return String::new();
	}
	let mut line = String::from("export");
	for (name, value) in env {
		line.push(' ');
		line.push_str(name);
		line.push('=');
		line.push_str(&shell_quote(value));
	}
	line.push_str("; ");
	line
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn environment_is_parsed_between_markers() {
		let text = format!(
			"Welcome banner\nPATH=/wrong\n{ENV_BEGIN}\nPATH=/home/u/.nvm/versions/node/v22/bin:/usr/bin\n\
			 NVM_DIR=/home/u/.nvm\nMULTI=line one\nline two\nSECRET_TOKEN=x\nLC_ALL=tr_TR.UTF-8\n{ENV_END}\n"
		);
		let vars = parse_environment(&text);
		assert_eq!(
			vars,
			vec![
				(
					"PATH".into(),
					"/home/u/.nvm/versions/node/v22/bin:/usr/bin".into()
				),
				("NVM_DIR".into(), "/home/u/.nvm".into()),
				("LC_ALL".into(), "tr_TR.UTF-8".into()),
			]
		);
		assert_eq!(
			export_prefix(&vars[..2]),
			"export PATH=/home/u/.nvm/versions/node/v22/bin:/usr/bin NVM_DIR=/home/u/.nvm; "
		);
		assert_eq!(sh("echo 'a b'"), "sh -c 'echo '\\''a b'\\'''");
	}
}
