//! An in-process SSH and SFTP server for tests, built with the same crates as
//! the client. It serves a real folder, runs commands with `sh` (Git's `sh`
//! on Windows), and can drop every connection or stall writes on demand.
//!
//! Remote paths are the local paths in POSIX form: identical on Linux, and
//! `/c/Users/...` for `C:\Users\...` on Windows, which Git's `sh` understands
//! as well.
use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;
use russh::keys::PrivateKey;
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet};
use russh_sftp::protocol::{
	Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, Status,
	StatusCode, Version,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::{HostKeyQuestion, HostSettings, Prompter, Secret, SecretRequest};
use crate::fs::BoxFuture;

/// The test keys in `fixtures/`.
pub mod keys {
	use russh::keys::PrivateKey;

	fn decode(text: &str, passphrase: Option<&str>) -> PrivateKey {
		russh::keys::decode_secret_key(text, passphrase).expect("fixture key")
	}

	pub const CLIENT: &str = include_str!("fixtures/client");
	pub const CLIENT_ENCRYPTED: &str = include_str!("fixtures/client_encrypted");
	pub const CLIENT_PASSPHRASE: &str = "kilit-ğ";

	pub fn host_a() -> PrivateKey {
		decode(include_str!("fixtures/host_a"), None)
	}

	pub fn host_b() -> PrivateKey {
		decode(include_str!("fixtures/host_b"), None)
	}

	pub fn client() -> PrivateKey {
		decode(CLIENT, None)
	}
}

pub const USER: &str = "tester";
pub const PASSWORD: &str = "pässwörd ğ";

/// The POSIX form of a local path.
pub fn remote_path(local: &Path) -> String {
	let text = local.to_string_lossy().replace('\\', "/");
	let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
	if cfg!(windows) {
		let mut chars = text.chars();
		if let (Some(drive), Some(':')) = (chars.next(), chars.next()) {
			return format!("/{}{}", drive.to_ascii_lowercase(), chars.as_str());
		}
	}
	text
}

/// The local path of a POSIX path served by the test server.
pub fn local_path(remote: &str) -> PathBuf {
	if cfg!(windows) {
		let mut parts = remote.trim_start_matches('/').splitn(2, '/');
		let drive = parts.next().unwrap_or("c");
		let rest = parts.next().unwrap_or("");
		PathBuf::from(format!("{}:/{}", drive.to_ascii_uppercase(), rest))
	} else {
		PathBuf::from(remote)
	}
}

/// Finds `sh`: on Windows the one that comes with Git.
pub fn find_sh() -> Option<PathBuf> {
	if !cfg!(windows) {
		return Some(PathBuf::from("sh"));
	}
	let path = std::env::var_os("PATH")?;
	for dir in std::env::split_paths(&path) {
		if dir.join("git.exe").is_file() {
			for ancestor in dir.ancestors().take(3) {
				for candidate in ["usr/bin/sh.exe", "bin/sh.exe"] {
					let sh = ancestor.join(candidate);
					if sh.is_file() {
						return Some(sh);
					}
				}
			}
		}
	}
	let default = PathBuf::from(r"C:\Program Files\Git\usr\bin\sh.exe");
	default.is_file().then_some(default)
}

/// Switches shared by the server and its sessions.
#[derive(Default)]
struct Shared {
	sessions: Mutex<Vec<JoinHandle<()>>>,
	/// While set, SFTP writes never finish.
	stall_writes: AtomicBool,
	/// Signalled when a stalled write starts.
	write_stalled: Notify,
	/// Signalled when a command starts, with its count.
	commands: AtomicU64,
	/// Ask for the password with a keyboard-interactive prompt.
	keyboard_interactive: AtomicBool,
}

pub struct TestServer {
	pub port: u16,
	/// The served folder; remote paths under it are `remote_path(root)`.
	pub root: PathBuf,
	host_key: PrivateKey,
	shared: Arc<Shared>,
	accept: JoinHandle<()>,
	_dir: Option<tempfile::TempDir>,
}

impl TestServer {
	/// Starts a server on a free port, serving a new temporary folder.
	pub async fn start() -> Self {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path().canonicalize().unwrap();
		Self::start_with(root, keys::host_a(), None, Some(dir)).await
	}

	/// Starts a server with a given host key, root and port.
	pub async fn start_with(
		root: PathBuf,
		host_key: PrivateKey,
		port: Option<u16>,
		dir: Option<tempfile::TempDir>,
	) -> Self {
		let listener = tokio::net::TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
			.await
			.unwrap();
		let port = listener.local_addr().unwrap().port();
		let config = Arc::new(russh::server::Config {
			keys: vec![host_key.clone()],
			methods: MethodSet::from(
				&[
					MethodKind::PublicKey,
					MethodKind::Password,
					MethodKind::KeyboardInteractive,
				][..],
			),
			auth_rejection_time: std::time::Duration::from_millis(10),
			auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
			..Default::default()
		});
		let shared = Arc::new(Shared::default());
		let accept = {
			let shared = shared.clone();
			let root = root.clone();
			tokio::spawn(async move {
				while let Ok((stream, address)) = listener.accept().await {
					let handler = SshSession {
						root: root.clone(),
						shared: shared.clone(),
						channels: Default::default(),
						_address: address,
					};
					let config = config.clone();
					let task = tokio::spawn(async move {
						if let Ok((_, session)) =
							russh::server::start_stream(config, stream, handler).await
						{
							let _ = session.await;
						}
					});
					shared.sessions.lock().push(task);
				}
			})
		};
		Self {
			port,
			root,
			host_key,
			shared,
			accept,
			_dir: dir,
		}
	}

	pub fn home(&self) -> String {
		remote_path(&self.root)
	}

	pub fn host_public_key(&self) -> russh::keys::PublicKey {
		self.host_key.public_key().clone()
	}

	/// Drops every open connection, as a network failure would.
	pub fn disconnect_all(&self) {
		for task in self.shared.sessions.lock().drain(..) {
			task.abort();
		}
	}

	/// Makes SFTP writes hang until the connection drops.
	pub fn stall_writes(&self, stall: bool) {
		self.shared.stall_writes.store(stall, Ordering::SeqCst);
	}

	/// Waits until a write is stalled.
	pub async fn write_stalled(&self) {
		self.shared.write_stalled.notified().await;
	}

	/// Turns keyboard-interactive login on (off by default).
	pub fn keyboard_interactive(&self, on: bool) {
		self.shared.keyboard_interactive.store(on, Ordering::SeqCst);
	}

	pub fn commands_run(&self) -> u64 {
		self.shared.commands.load(Ordering::SeqCst)
	}

	/// Stops accepting and drops all connections.
	pub fn stop(mut self) -> (PathBuf, u16, Option<tempfile::TempDir>) {
		self.accept.abort();
		self.disconnect_all();
		(self.root.clone(), self.port, self._dir.take())
	}

	/// Settings that connect to this server with the test client key.
	pub fn settings(&self, known_hosts: &Path, identity: Option<&Path>) -> HostSettings {
		HostSettings {
			label: "test-server".into(),
			host_name: "127.0.0.1".into(),
			port: self.port,
			user: USER.into(),
			identity_files: identity.map(Path::to_path_buf).into_iter().collect(),
			identities_only: true,
			use_agent: false,
			proxy_jump: Vec::new(),
			known_hosts: vec![known_hosts.to_path_buf()],
			warnings: Vec::new(),
		}
	}
}

impl Drop for TestServer {
	fn drop(&mut self) {
		self.accept.abort();
		for task in self.shared.sessions.lock().drain(..) {
			task.abort();
		}
	}
}

struct SshSession {
	root: PathBuf,
	shared: Arc<Shared>,
	channels: Arc<tokio::sync::Mutex<HashMap<ChannelId, Channel<Msg>>>>,
	_address: SocketAddr,
}

impl russh::server::Handler for SshSession {
	type Error = anyhow::Error;

	async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
		Ok(if user == USER && password == PASSWORD {
			Auth::Accept
		} else {
			reject_keeping_methods()
		})
	}

	async fn auth_keyboard_interactive<'a>(
		&'a mut self,
		user: &str,
		_submethods: &str,
		response: Option<russh::server::Response<'a>>,
	) -> Result<Auth, Self::Error> {
		if !self.shared.keyboard_interactive.load(Ordering::SeqCst) {
			return Ok(Auth::reject());
		}
		Ok(match response {
			None => Auth::Partial {
				name: "".into(),
				instructions: "Test server login".into(),
				prompts: vec![("Parola: ".into(), false)].into(),
			},
			Some(mut answers) => {
				let answer = answers
					.next()
					.map(|bytes| String::from_utf8_lossy(&bytes).to_string());
				if user == USER && answer.as_deref() == Some(PASSWORD) {
					Auth::Accept
				} else {
					reject_keeping_methods()
				}
			}
		})
	}

	async fn auth_publickey(
		&mut self,
		user: &str,
		key: russh::server::VerifiedPublicKey<'_>,
	) -> Result<Auth, Self::Error> {
		let allowed = [
			keys::client().public_key().clone(),
			russh::keys::decode_secret_key(keys::CLIENT_ENCRYPTED, Some(keys::CLIENT_PASSPHRASE))
				.unwrap()
				.public_key()
				.clone(),
		];
		Ok(
			if user == USER
				&& allowed
					.iter()
					.any(|allowed| allowed.key_data() == key.public_key.key_data())
			{
				Auth::Accept
			} else {
				Auth::reject()
			},
		)
	}

	async fn channel_open_session(
		&mut self,
		channel: Channel<Msg>,
		reply: russh::server::ChannelOpenHandle,
		_session: &mut Session,
	) -> Result<(), Self::Error> {
		self.channels.lock().await.insert(channel.id(), channel);
		reply.accept().await;
		Ok(())
	}

	async fn channel_open_direct_tcpip(
		&mut self,
		channel: Channel<Msg>,
		host_to_connect: &str,
		port_to_connect: u32,
		_originator_address: &str,
		_originator_port: u32,
		reply: russh::server::ChannelOpenHandle,
		_session: &mut Session,
	) -> Result<(), Self::Error> {
		// Forward to a local port, so one test server can be its own jump host.
		let Ok(stream) =
			tokio::net::TcpStream::connect((host_to_connect, port_to_connect as u16)).await
		else {
			return Ok(());
		};
		reply.accept().await;
		tokio::spawn(async move {
			let mut channel = channel.into_stream();
			let mut stream = stream;
			let _ = tokio::io::copy_bidirectional(&mut channel, &mut stream).await;
		});
		Ok(())
	}

	async fn subsystem_request(
		&mut self,
		channel_id: ChannelId,
		name: &str,
		session: &mut Session,
	) -> Result<(), Self::Error> {
		let channel = self.channels.lock().await.remove(&channel_id);
		match (name, channel) {
			("sftp", Some(channel)) => {
				session.channel_success(channel_id)?;
				let sftp = Sftp {
					home: self.root.clone(),
					shared: self.shared.clone(),
					handles: HashMap::new(),
					next: 0,
				};
				russh_sftp::server::run(channel.into_stream(), sftp).await;
			}
			_ => session.channel_failure(channel_id)?,
		}
		Ok(())
	}

	async fn exec_request(
		&mut self,
		channel_id: ChannelId,
		data: &[u8],
		session: &mut Session,
	) -> Result<(), Self::Error> {
		let Some(channel) = self.channels.lock().await.remove(&channel_id) else {
			session.channel_failure(channel_id)?;
			return Ok(());
		};
		let Some(sh) = find_sh() else {
			session.channel_failure(channel_id)?;
			return Ok(());
		};
		session.channel_success(channel_id)?;
		self.shared.commands.fetch_add(1, Ordering::SeqCst);
		let command = String::from_utf8_lossy(data).to_string();
		let handle = session.handle();
		let root = self.root.clone();
		tokio::spawn(async move {
			let mut process = tokio::process::Command::new(sh);
			process
				.arg("-c")
				.arg(&command)
				.current_dir(&root)
				.env("HOME", &root)
				.env_remove("SHELL")
				.stdin(std::process::Stdio::piped())
				.stdout(std::process::Stdio::piped())
				.stderr(std::process::Stdio::piped())
				.kill_on_drop(true);
			#[cfg(unix)]
			process.process_group(0);
			// Git for Windows' sh rewrites arguments that look like POSIX
			// paths (such as `/`) before it starts a Windows program like
			// rg.exe. A real remote host does not.
			#[cfg(windows)]
			process.env("MSYS_NO_PATHCONV", "1");
			let Ok(mut child) = process.spawn() else {
				let _ = handle.exit_status_request(channel_id, 127).await;
				let _ = handle.close(channel_id).await;
				return;
			};
			let mut stdin = child.stdin.take();
			let mut stdout = child.stdout.take().unwrap();
			let mut stderr = child.stderr.take().unwrap();
			let out_handle = handle.clone();
			let out = tokio::spawn(async move {
				let mut buffer = vec![0; 32 * 1024];
				while let Ok(read) = stdout.read(&mut buffer).await {
					if read == 0
						|| out_handle
							.data(channel_id, buffer[..read].to_vec())
							.await
							.is_err()
					{
						break;
					}
				}
			});
			let err_handle = handle.clone();
			let err = tokio::spawn(async move {
				let mut buffer = vec![0; 32 * 1024];
				while let Ok(read) = stderr.read(&mut buffer).await {
					if read == 0
						|| err_handle
							.extended_data(channel_id, 1, buffer[..read].to_vec())
							.await
							.is_err()
					{
						break;
					}
				}
			});
			let (mut reader, _writer) = channel.split();
			let status = loop {
				tokio::select! {
					status = child.wait() => break status.ok().and_then(|status| status.code()),
					message = reader.wait() => match message {
						Some(ChannelMsg::Data { data }) => {
							if let Some(input) = stdin.as_mut() {
								let _ = input.write_all(&data).await;
							}
						}
						Some(ChannelMsg::Eof) => stdin = None,
						Some(ChannelMsg::Close) | None => {
							// The client went away: end the command.
							let _ = child.start_kill();
							break None;
						}
						_ => {}
					}
				}
			};
			let _ = out.await;
			let _ = err.await;
			let _ = handle
				.exit_status_request(channel_id, status.unwrap_or(255) as u32)
				.await;
			let _ = handle.eof(channel_id).await;
			let _ = handle.close(channel_id).await;
		});
		Ok(())
	}
}

/// Like OpenSSH, a failed attempt does not remove the method.
fn reject_keeping_methods() -> Auth {
	Auth::Reject {
		proceed_with_methods: Some(MethodSet::from(
			&[
				MethodKind::PublicKey,
				MethodKind::Password,
				MethodKind::KeyboardInteractive,
			][..],
		)),
		partial_success: false,
	}
}

enum Open {
	File(std::fs::File),
	Dir { entries: Vec<File>, done: bool },
}

struct Sftp {
	home: PathBuf,
	shared: Arc<Shared>,
	handles: HashMap<String, Open>,
	next: u64,
}

fn ok(id: u32) -> Status {
	Status {
		id,
		status_code: StatusCode::Ok,
		error_message: "Ok".into(),
		language_tag: "en-US".into(),
	}
}

fn io_status(error: std::io::Error) -> StatusCode {
	match error.kind() {
		std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
		std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
		_ => StatusCode::Failure,
	}
}

fn attrs_of(path: &Path, follow: bool) -> Result<FileAttributes, StatusCode> {
	let metadata = if follow {
		std::fs::metadata(path)
	} else {
		std::fs::symlink_metadata(path)
	}
	.map_err(io_status)?;
	let mut attrs = FileAttributes::from(&metadata);
	if cfg!(windows) {
		let mut mode = if metadata.permissions().readonly() {
			0o444
		} else {
			0o644
		};
		if metadata.is_dir() {
			mode |= 0o111;
		}
		attrs.permissions = Some(attrs.permissions.unwrap_or(0) & !0o7777 | mode);
	}
	Ok(attrs)
}

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
	}
	#[cfg(not(unix))]
	{
		let mut permissions = std::fs::metadata(path)?.permissions();
		permissions.set_readonly(mode & 0o222 == 0);
		std::fs::set_permissions(path, permissions)
	}
}

impl Sftp {
	fn local(&self, path: &str) -> PathBuf {
		if path.starts_with('/') {
			local_path(path)
		} else if path.is_empty() || path == "." {
			self.home.clone()
		} else {
			self.home.join(path)
		}
	}

	fn add(&mut self, open: Open) -> String {
		self.next += 1;
		let handle = format!("h{}", self.next);
		self.handles.insert(handle.clone(), open);
		handle
	}
}

fn handle_key(handle: &SftpHandle) -> String {
	String::from_utf8_lossy(handle.as_bytes()).to_string()
}

fn read_string(data: &[u8], at: &mut usize) -> Option<String> {
	let len = u32::from_be_bytes(data.get(*at..*at + 4)?.try_into().ok()?) as usize;
	*at += 4;
	let text = String::from_utf8_lossy(data.get(*at..*at + len)?).to_string();
	*at += len;
	Some(text)
}

impl russh_sftp::server::Handler for Sftp {
	type Error = StatusCode;

	fn unimplemented(&self) -> Self::Error {
		StatusCode::OpUnsupported
	}

	async fn init(
		&mut self,
		_version: u32,
		_extensions: HashMap<String, String>,
	) -> Result<Version, Self::Error> {
		let mut version = Version::new();
		version
			.extensions
			.insert("posix-rename@openssh.com".into(), "1".into());
		Ok(version)
	}

	async fn open(
		&mut self,
		id: u32,
		filename: String,
		flags: OpenFlags,
		attrs: FileAttributes,
	) -> Result<Handle, Self::Error> {
		let path = self.local(&filename);
		let mut options = std::fs::OpenOptions::new();
		options
			.read(flags.contains(OpenFlags::READ))
			.write(flags.contains(OpenFlags::WRITE) || flags.contains(OpenFlags::APPEND))
			.append(flags.contains(OpenFlags::APPEND))
			.truncate(flags.contains(OpenFlags::TRUNCATE));
		if flags.contains(OpenFlags::EXCLUDE) {
			options.create_new(true);
		} else if flags.contains(OpenFlags::CREATE) {
			options.create(true);
		}
		let existed = path.exists();
		let file = options.open(&path).map_err(io_status)?;
		if !existed && let Some(mode) = attrs.permissions {
			let _ = set_mode(&path, mode);
		}
		let handle = self.add(Open::File(file));
		Ok(Handle {
			id,
			handle: handle.into(),
		})
	}

	async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
		self.handles.remove(&handle_key(&handle));
		Ok(ok(id))
	}

	async fn read(
		&mut self,
		id: u32,
		handle: SftpHandle,
		offset: u64,
		len: u32,
	) -> Result<Data, Self::Error> {
		let Some(Open::File(file)) = self.handles.get_mut(&handle_key(&handle)) else {
			return Err(StatusCode::Failure);
		};
		file.seek(SeekFrom::Start(offset)).map_err(io_status)?;
		let mut data = vec![0; len as usize];
		let read = file.read(&mut data).map_err(io_status)?;
		if read == 0 {
			return Err(StatusCode::Eof);
		}
		data.truncate(read);
		Ok(Data { id, data })
	}

	async fn write(
		&mut self,
		id: u32,
		handle: SftpHandle,
		offset: u64,
		data: Vec<u8>,
	) -> Result<Status, Self::Error> {
		if self.shared.stall_writes.load(Ordering::SeqCst) {
			self.shared.write_stalled.notify_waiters();
			std::future::pending::<()>().await;
		}
		let Some(Open::File(file)) = self.handles.get_mut(&handle_key(&handle)) else {
			return Err(StatusCode::Failure);
		};
		file.seek(SeekFrom::Start(offset)).map_err(io_status)?;
		file.write_all(&data).map_err(io_status)?;
		Ok(ok(id))
	}

	async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
		Ok(Attrs {
			id,
			attrs: attrs_of(&self.local(&path), false)?,
		})
	}

	async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
		Ok(Attrs {
			id,
			attrs: attrs_of(&self.local(&path), true)?,
		})
	}

	async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
		let Some(Open::File(file)) = self.handles.get(&handle_key(&handle)) else {
			return Err(StatusCode::Failure);
		};
		let metadata = file.metadata().map_err(io_status)?;
		Ok(Attrs {
			id,
			attrs: FileAttributes::from(&metadata),
		})
	}

	async fn setstat(
		&mut self,
		id: u32,
		path: String,
		attrs: FileAttributes,
	) -> Result<Status, Self::Error> {
		if let Some(mode) = attrs.permissions {
			set_mode(&self.local(&path), mode).map_err(io_status)?;
		}
		Ok(ok(id))
	}

	async fn fsetstat(
		&mut self,
		id: u32,
		_handle: SftpHandle,
		_attrs: FileAttributes,
	) -> Result<Status, Self::Error> {
		Ok(ok(id))
	}

	async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
		let dir = self.local(&path);
		let mut entries = Vec::new();
		for entry in std::fs::read_dir(&dir).map_err(io_status)?.flatten() {
			let name = entry.file_name().to_string_lossy().to_string();
			let attrs = attrs_of(&entry.path(), false)?;
			entries.push(File::new(name, attrs));
		}
		let handle = self.add(Open::Dir {
			entries,
			done: false,
		});
		Ok(Handle {
			id,
			handle: handle.into(),
		})
	}

	async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
		let Some(Open::Dir { entries, done }) = self.handles.get_mut(&handle_key(&handle)) else {
			return Err(StatusCode::Failure);
		};
		if *done {
			return Err(StatusCode::Eof);
		}
		*done = true;
		Ok(Name {
			id,
			files: std::mem::take(entries),
		})
	}

	async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
		std::fs::remove_file(self.local(&filename)).map_err(io_status)?;
		Ok(ok(id))
	}

	async fn mkdir(
		&mut self,
		id: u32,
		path: String,
		_attrs: FileAttributes,
	) -> Result<Status, Self::Error> {
		std::fs::create_dir(self.local(&path)).map_err(io_status)?;
		Ok(ok(id))
	}

	async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
		std::fs::remove_dir(self.local(&path)).map_err(io_status)?;
		Ok(ok(id))
	}

	async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
		let local = self.local(&path);
		let resolved = local.canonicalize().unwrap_or(local);
		Ok(Name {
			id,
			files: vec![File::dummy(remote_path(&resolved))],
		})
	}

	async fn rename(
		&mut self,
		id: u32,
		oldpath: String,
		newpath: String,
	) -> Result<Status, Self::Error> {
		let to = self.local(&newpath);
		if to.exists() {
			// SFTP version 3: rename never replaces.
			return Err(StatusCode::Failure);
		}
		std::fs::rename(self.local(&oldpath), to).map_err(io_status)?;
		Ok(ok(id))
	}

	async fn readlink(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
		let target = std::fs::read_link(self.local(&path)).map_err(io_status)?;
		Ok(Name {
			id,
			files: vec![File::dummy(target.to_string_lossy().replace('\\', "/"))],
		})
	}

	async fn extended(
		&mut self,
		id: u32,
		request: String,
		data: Vec<u8>,
	) -> Result<Packet, Self::Error> {
		if request != "posix-rename@openssh.com" {
			return Err(StatusCode::OpUnsupported);
		}
		let mut at = 0;
		let from = read_string(&data, &mut at).ok_or(StatusCode::BadMessage)?;
		let to = read_string(&data, &mut at).ok_or(StatusCode::BadMessage)?;
		std::fs::rename(self.local(&from), self.local(&to)).map_err(io_status)?;
		Ok(Packet::Status(ok(id)))
	}
}

/// A prompter with fixed answers that records what it was asked.
#[derive(Default)]
pub struct ScriptedPrompter {
	pub trust: AtomicBool,
	pub secrets: Mutex<Vec<Option<String>>>,
	pub host_questions: Mutex<Vec<HostKeyQuestion>>,
	pub secret_requests: Mutex<Vec<SecretRequest>>,
}

impl ScriptedPrompter {
	pub fn new(trust: bool, secrets: Vec<Option<&str>>) -> Arc<Self> {
		Arc::new(Self {
			trust: AtomicBool::new(trust),
			secrets: Mutex::new(secrets.into_iter().map(|s| s.map(str::to_string)).collect()),
			..Default::default()
		})
	}
}

impl Prompter for ScriptedPrompter {
	fn trust_host_key(&self, question: HostKeyQuestion) -> BoxFuture<bool> {
		self.host_questions.lock().push(question);
		let trust = self.trust.load(Ordering::SeqCst);
		Box::pin(async move { Ok(trust) })
	}

	fn secret(&self, request: SecretRequest) -> BoxFuture<Option<Secret>> {
		self.secret_requests.lock().push(request);
		let mut secrets = self.secrets.lock();
		let answer = if secrets.is_empty() {
			None
		} else {
			secrets.remove(0)
		};
		Box::pin(async move { Ok(answer.map(Secret::new)) })
	}
}
