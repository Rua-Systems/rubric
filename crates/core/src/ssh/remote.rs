//! The [`FileSystem`] of a remote host: files over SFTP, searches and
//! processes over exec channels.
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, bail};
use parking_lot::Mutex;
use russh::ChannelMsg;
use russh_sftp::client::fs::Metadata as SftpMetadata;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncWriteExt as _, DuplexStream};
use tokio::sync::watch;

use super::SshHost;
use super::session::{self, Live, export_prefix, sh};
use crate::fs::process::{CommandSpec, Process, ProcessControl, posix_command_line, shell_quote};
use crate::fs::{BoxFuture, DirEntry, FileSystem, Metadata, WriteOutcome, sort_entries};
use crate::location::PathFlavor;
use crate::search::{SearchMatch, SearchQuery, search_line};

/// Files and commands on one SSH host.
pub struct SshFs {
	host: Arc<SshHost>,
}

impl SshFs {
	pub fn new(host: Arc<SshHost>) -> Self {
		Self { host }
	}

	pub fn host(&self) -> &Arc<SshHost> {
		&self.host
	}

	/// Runs an operation on the live connection and reports a dropped
	/// connection when it fails.
	fn op<T, F, Fut>(&self, f: F) -> BoxFuture<T>
	where
		T: Send + 'static,
		F: FnOnce(Arc<Live>) -> Fut + Send + 'static,
		Fut: Future<Output = anyhow::Result<T>> + Send + 'static,
	{
		let host = self.host.clone();
		crate::runtime::spawn(async move {
			let live = host.live().await?;
			let result = f(live.clone()).await;
			if result.is_err() {
				host.report_failure(&live);
			}
			result
		})
	}
}

fn to_metadata(attrs: &SftpMetadata, is_symlink: bool) -> Metadata {
	let mode = attrs.permissions;
	Metadata {
		is_dir: attrs.is_dir(),
		is_file: attrs.is_regular(),
		is_symlink,
		len: attrs.size.unwrap_or(0),
		modified_ns: attrs.mtime.map(|secs| secs as i128 * 1_000_000_000),
		mode: mode.map(|mode| mode & 0o7777),
		readonly: mode.is_some_and(|mode| mode & 0o222 == 0),
	}
}

fn sftp_error(error: russh_sftp::client::error::Error, what: &str, path: &str) -> anyhow::Error {
	use russh_sftp::client::error::Error;
	use russh_sftp::protocol::StatusCode;
	match &error {
		Error::Status(status) if status.status_code == StatusCode::NoSuchFile => {
			anyhow::Error::new(std::io::Error::new(
				std::io::ErrorKind::NotFound,
				format!("{path} does not exist"),
			))
		}
		Error::Status(status) if status.status_code == StatusCode::PermissionDenied => {
			anyhow::Error::new(std::io::Error::new(
				std::io::ErrorKind::PermissionDenied,
				format!("permission denied: {path}"),
			))
		}
		_ => anyhow::anyhow!("cannot {what} {path}: {error}"),
	}
}

fn parent(path: &str) -> String {
	PathFlavor::Posix.parent(path).unwrap_or_else(|| "/".into())
}

fn join(dir: &str, name: &str) -> String {
	PathFlavor::Posix.join(dir, name)
}

/// Follows symbolic links to the file they point at.
async fn resolve_links(live: &Live, path: &str) -> anyhow::Result<String> {
	let mut target = path.to_string();
	for _ in 0..16 {
		match live.sftp.symlink_metadata(target.clone()).await {
			Ok(attrs) if attrs.is_symlink() => {
				let link = live
					.sftp
					.read_link(target.clone())
					.await
					.map_err(|err| sftp_error(err, "read the link", &target))?;
				target = if link.starts_with('/') {
					link
				} else {
					join(&parent(&target), &link)
				};
			}
			_ => return Ok(target),
		}
	}
	bail!("{path}: too many levels of symbolic links")
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

async fn write_all(
	live: &Live,
	path: &str,
	data: &[u8],
	flags: OpenFlags,
	attrs: FileAttributes,
) -> anyhow::Result<()> {
	let mut file = live
		.sftp
		.open_with_flags_and_attributes(path.to_string(), flags, attrs)
		.await
		.map_err(|err| sftp_error(err, "open", path))?;
	file.write_all(data)
		.await
		.with_context(|| format!("cannot write {path}"))?;
	file.flush()
		.await
		.with_context(|| format!("cannot write {path}"))?;
	// fsync where the server supports it.
	let _ = file.sync_all().await;
	file.shutdown()
		.await
		.with_context(|| format!("cannot close {path}"))?;
	Ok(())
}

/// Saves through a temporary file and an atomic rename. Falls back to
/// writing in place when the folder is not writable or the server cannot
/// replace files atomically.
async fn write_file(live: &Live, path: &str, data: Vec<u8>) -> anyhow::Result<WriteOutcome> {
	let target = resolve_links(live, path).await?;
	let existing = live.sftp.metadata(target.clone()).await.ok();
	let mode = existing
		.as_ref()
		.and_then(|attrs| attrs.permissions)
		.map(|mode| mode & 0o7777);
	let name = PathFlavor::Posix
		.file_name(&target)
		.unwrap_or("file")
		.to_string();
	let temp = join(
		&parent(&target),
		&format!(
			".{name}.rubric-{}-{}.tmp",
			std::process::id(),
			TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
		),
	);
	let mut attrs = FileAttributes::empty();
	attrs.permissions = Some(mode.unwrap_or(0o644));
	let exclusive = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
	let in_place = match write_all(live, &temp, &data, exclusive, attrs).await {
		Ok(()) => {
			if let Some(mode) = mode {
				let mut set = FileAttributes::empty();
				set.permissions = Some(mode);
				let _ = live.sftp.set_metadata(temp.clone(), set).await;
			}
			match live.sftp.posix_rename(temp.clone(), target.clone()).await {
				Ok(true) => false,
				Ok(false) => {
					// No atomic replace on this server: write in place.
					let _ = live.sftp.remove_file(temp.clone()).await;
					true
				}
				Err(err) => {
					let _ = live.sftp.remove_file(temp.clone()).await;
					return Err(sftp_error(err, "replace", &target));
				}
			}
		}
		Err(err) => {
			if live.is_closed() {
				return Err(err);
			}
			log::info!("writing {target} in place: {err:#}");
			let _ = live.sftp.remove_file(temp.clone()).await;
			true
		}
	};
	if in_place {
		let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
		let mut attrs = FileAttributes::empty();
		attrs.permissions = Some(mode.unwrap_or(0o644));
		write_all(live, &target, &data, flags, attrs).await?;
	}
	let attrs = live
		.sftp
		.metadata(target.clone())
		.await
		.map_err(|err| sftp_error(err, "read the details of", &target))?;
	Ok(WriteOutcome {
		metadata: to_metadata(&attrs, target != path),
		in_place,
	})
}

/// Refuses paths whose removal would be a disaster.
fn check_deletable(path: &str, home: &str) -> anyhow::Result<()> {
	let trimmed = path.trim_end_matches('/');
	if trimmed.is_empty() || !path.starts_with('/') || trimmed == home.trim_end_matches('/') {
		bail!("Refusing to delete {path}.");
	}
	Ok(())
}

impl FileSystem for SshFs {
	fn flavor(&self) -> PathFlavor {
		PathFlavor::Posix
	}

	fn list(&self, dir: &str) -> BoxFuture<Vec<DirEntry>> {
		let dir = dir.to_string();
		self.op(move |live| async move {
			let read = live
				.sftp
				.read_dir(dir.clone())
				.await
				.map_err(|err| sftp_error(err, "list", &dir))?;
			let mut entries = Vec::new();
			for entry in read {
				let name = entry.file_name();
				if name == "." || name == ".." {
					continue;
				}
				let path = join(&dir, &name);
				let attrs = entry.metadata();
				let is_symlink = attrs.is_symlink();
				let is_dir = if is_symlink {
					live.sftp
						.metadata(path.clone())
						.await
						.map(|target| target.is_dir())
						.unwrap_or(false)
				} else {
					attrs.is_dir()
				};
				entries.push(DirEntry {
					name,
					path,
					is_dir,
					is_symlink,
				});
			}
			sort_entries(&mut entries);
			Ok(entries)
		})
	}

	fn stat(&self, path: &str) -> BoxFuture<Metadata> {
		let path = path.to_string();
		self.op(move |live| async move {
			let link = live
				.sftp
				.symlink_metadata(path.clone())
				.await
				.map_err(|err| sftp_error(err, "read the details of", &path))?;
			let attrs = if link.is_symlink() {
				live.sftp
					.metadata(path.clone())
					.await
					.map_err(|err| sftp_error(err, "read the details of", &path))?
			} else {
				link.clone()
			};
			Ok(to_metadata(&attrs, link.is_symlink()))
		})
	}

	fn exists(&self, path: &str) -> BoxFuture<bool> {
		let path = path.to_string();
		self.op(move |live| async move {
			live.sftp
				.try_exists(path.clone())
				.await
				.map_err(|err| sftp_error(err, "check", &path))
		})
	}

	fn read(&self, path: &str) -> BoxFuture<Vec<u8>> {
		let path = path.to_string();
		self.op(move |live| async move {
			live.sftp
				.read(path.clone())
				.await
				.map_err(|err| sftp_error(err, "read", &path))
		})
	}

	fn write(&self, path: &str, data: Vec<u8>) -> BoxFuture<WriteOutcome> {
		let path = path.to_string();
		self.op(move |live| async move { write_file(&live, &path, data).await })
	}

	fn rename(&self, from: &str, to: &str) -> BoxFuture<()> {
		let (from, to) = (from.to_string(), to.to_string());
		self.op(move |live| async move {
			if live.sftp.try_exists(to.clone()).await.unwrap_or(false) {
				bail!("{to} already exists");
			}
			live.sftp
				.rename(from.clone(), to.clone())
				.await
				.map_err(|err| sftp_error(err, "rename", &from))
		})
	}

	fn create_file(&self, path: &str) -> BoxFuture<()> {
		let path = path.to_string();
		self.op(move |live| async move {
			let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
			let mut attrs = FileAttributes::empty();
			attrs.permissions = Some(0o644);
			write_all(&live, &path, &[], flags, attrs).await
		})
	}

	fn create_dir(&self, path: &str) -> BoxFuture<()> {
		let path = path.to_string();
		self.op(move |live| async move {
			live.sftp
				.create_dir(path.clone())
				.await
				.map_err(|err| sftp_error(err, "create", &path))
		})
	}

	fn delete(&self, path: &str) -> BoxFuture<()> {
		let path = path.to_string();
		self.op(move |live| async move {
			check_deletable(&path, &live.home)?;
			let attrs = live
				.sftp
				.symlink_metadata(path.clone())
				.await
				.map_err(|err| sftp_error(err, "delete", &path))?;
			if attrs.is_dir() {
				let output = session::exec_capture(
					&live.handle,
					&sh(&format!("rm -rf -- {}", shell_quote(&path))),
					64 * 1024,
				)
				.await?;
				if output.status != Some(0) {
					bail!(
						"cannot delete {path}: {}",
						String::from_utf8_lossy(&output.stderr).trim()
					);
				}
				Ok(())
			} else {
				live.sftp
					.remove_file(path.clone())
					.await
					.map_err(|err| sftp_error(err, "delete", &path))
			}
		})
	}

	fn deletes_to_trash(&self) -> bool {
		false
	}

	fn search(&self, root: &str, query: SearchQuery) -> BoxFuture<Vec<SearchMatch>> {
		let root = root.to_string();
		self.op(move |live| async move { search(&live, &root, &query).await })
	}

	fn files(&self, root: &str, limit: usize) -> BoxFuture<Vec<String>> {
		let root = root.to_string();
		self.op(move |live| async move { files(&live, &root, limit).await })
	}

	fn spawn(&self, command: CommandSpec) -> BoxFuture<Process> {
		let host = self.host.clone();
		self.op(move |live| async move { spawn(host, live, command).await })
	}

	fn home_dir(&self) -> BoxFuture<String> {
		self.op(|live| async move { Ok(live.home.clone()) })
	}
}

// ----- search and file lists -----

/// One search command: `rg`, else `git grep` in a repository, else `grep`.
/// Each prints `path NUL line-number ...` lines; the regex is applied again
/// locally, so all three give the same matches.
fn search_script(root: &str, query: &SearchQuery) -> String {
	let pattern = shell_quote(&query.pattern);
	let case = if query.case_sensitive { "" } else { " -i" };
	let word = if query.whole_word { " -w" } else { "" };
	let rg_mode = if query.regex { "" } else { " -F" };
	let grep_mode = if query.regex { " -E" } else { " -F" };
	format!(
		"cd {root} || exit 2\n\
		 if command -v rg >/dev/null 2>&1; then\n\
		 \texec rg --no-heading --with-filename --line-number --null --color never --no-messages \
		 --path-separator / --hidden --no-require-git --glob '!.git'{rg_mode}{case}{word} -e {pattern} .\n\
		 elif command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then\n\
		 \texec git grep -z -n -I --untracked --exclude-standard --no-color{grep_mode}{case}{word} -e {pattern}\n\
		 else\n\
		 \texec grep -r -n -I -Z --exclude-dir=.git --exclude-dir=node_modules{grep_mode}{case}{word} -e {pattern} .\n\
		 fi",
		root = shell_quote(root),
	)
}

/// Parses `path NUL line:text` (rg, grep) and `path NUL line NUL text`
/// (git grep) lines.
fn parse_search_line(line: &str) -> Option<(String, u32, &str)> {
	let (path, rest) = line.split_once('\0')?;
	let (number, text) = match rest.split_once('\0') {
		Some((number, text)) if number.bytes().all(|b| b.is_ascii_digit()) => (number, text),
		_ => rest.split_once(':')?,
	};
	let number: u32 = number.parse().ok()?;
	let path = path.strip_prefix("./").unwrap_or(path).to_string();
	Some((path, number.checked_sub(1)?, text))
}

async fn search(live: &Live, root: &str, query: &SearchQuery) -> anyhow::Result<Vec<SearchMatch>> {
	let regex = query.to_regex()?;
	let script = search_script(root, query);
	let output = session::exec_capture(&live.handle, &sh(&script), 32 * 1024 * 1024).await?;
	// rg, grep and git grep exit with 1 when nothing matched.
	if !matches!(output.status, Some(0) | Some(1)) && !output.truncated && output.stdout.is_empty()
	{
		bail!(
			"search failed on the remote host: {}",
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	let text = String::from_utf8_lossy(&output.stdout);
	let mut results = Vec::new();
	for line in text.lines() {
		let Some((path, number, line_text)) = parse_search_line(line) else {
			continue;
		};
		if !search_line(
			&path,
			number,
			line_text,
			&regex,
			query.max_results,
			&mut results,
		) {
			break;
		}
	}
	results.sort_by(|a, b| {
		a.path
			.cmp(&b.path)
			.then(a.line.cmp(&b.line))
			.then(a.start.cmp(&b.start))
	});
	Ok(results)
}

async fn files(live: &Live, root: &str, limit: usize) -> anyhow::Result<Vec<String>> {
	let script = format!(
		"cd {} || exit 2\n\
		 if command -v rg >/dev/null 2>&1; then\n\
		 \texec rg --files --null --path-separator / --hidden --no-require-git --glob '!.git' --no-messages\n\
		 elif command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then\n\
		 \texec git ls-files -z --cached --others --exclude-standard\n\
		 else\n\
		 \texec find . -name .git -prune -o -name node_modules -prune -o -type f -print0\n\
		 fi",
		shell_quote(root)
	);
	let output = session::exec_capture(&live.handle, &sh(&script), 64 * 1024 * 1024).await?;
	if output.status == Some(2) && output.stdout.is_empty() {
		bail!(
			"cannot list {root}: {}",
			String::from_utf8_lossy(&output.stderr).trim()
		);
	}
	let mut files: Vec<String> = output
		.stdout
		.split(|byte| *byte == 0)
		.filter(|path| !path.is_empty())
		.map(|path| {
			let path = String::from_utf8_lossy(path);
			path.strip_prefix("./").unwrap_or(&path).to_string()
		})
		.take(limit)
		.collect();
	files.sort();
	Ok(files)
}

// ----- processes -----

const PID_MARKER: &str = "__RUBRIC_PID__ ";

/// Kills a process, its process group and all its descendants.
fn kill_script(pid: u32) -> String {
	format!(
		"tree() {{ for c in $(pgrep -P \"$1\" 2>/dev/null || ps -o pid= --ppid \"$1\" 2>/dev/null); do tree \"$c\"; done; echo \"$1\"; }}\n\
		 pids=$(tree {pid})\n\
		 pg=$(ps -o pgid= -p {pid} 2>/dev/null | tr -d ' ')\n\
		 kill -TERM $pids 2>/dev/null\n\
		 [ -n \"$pg\" ] && [ \"$pg\" != 0 ] && [ \"$pg\" != 1 ] && kill -TERM -- -\"$pg\" 2>/dev/null\n\
		 sleep 1\n\
		 kill -KILL $pids 2>/dev/null\n\
		 [ -n \"$pg\" ] && [ \"$pg\" != 0 ] && [ \"$pg\" != 1 ] && kill -KILL -- -\"$pg\" 2>/dev/null\n\
		 exit 0"
	)
}

struct RemoteProcess {
	host: Arc<SshHost>,
	pid: Arc<Mutex<Option<u32>>>,
	exit: watch::Receiver<Option<Option<i32>>>,
	close: Arc<tokio::sync::Notify>,
}

impl ProcessControl for RemoteProcess {
	fn kill_tree(&self) -> BoxFuture<()> {
		let host = self.host.clone();
		let pid = *self.pid.lock();
		let close = self.close.clone();
		crate::runtime::spawn(async move {
			if let Some(pid) = pid
				&& let Ok(live) = host.live().await
			{
				let _ = session::exec_capture(&live.handle, &sh(&kill_script(pid)), 4096).await;
			}
			close.notify_one();
			Ok(())
		})
	}

	fn wait(&self) -> BoxFuture<Option<i32>> {
		let mut exit = self.exit.clone();
		crate::runtime::spawn(async move {
			loop {
				if let Some(code) = *exit.borrow_and_update() {
					return Ok(code);
				}
				if exit.changed().await.is_err() {
					return Ok(None);
				}
			}
		})
	}
}

async fn spawn(host: Arc<SshHost>, live: Arc<Live>, spec: CommandSpec) -> anyhow::Result<Process> {
	let script = format!(
		"{}echo \"{PID_MARKER}$$\"; {}",
		export_prefix(&live.env),
		posix_command_line(&spec)
	);
	let channel = live
		.handle
		.channel_open_session()
		.await
		.context("cannot open a channel")?;
	channel
		.exec(true, sh(&script))
		.await
		.context("cannot start the command")?;
	let (mut read_half, write_half) = channel.split();

	let (stdout_tx, stdout_rx) = tokio::io::duplex(64 * 1024);
	let (stderr_tx, stderr_rx) = tokio::io::duplex(64 * 1024);
	let (exit_tx, exit_rx) = watch::channel(None);
	let pid = Arc::new(Mutex::new(None));
	let close = Arc::new(tokio::sync::Notify::new());
	let stdin = write_half.make_writer();

	{
		let pid = pid.clone();
		let close = close.clone();
		crate::runtime::handle().spawn(async move {
			let _keep_alive = live;
			let mut stdout: Option<DuplexStream> = Some(stdout_tx);
			let mut stderr: Option<DuplexStream> = Some(stderr_tx);
			let mut first_line = Vec::new();
			let mut seen_pid = false;
			let mut code = None;
			loop {
				let message = tokio::select! {
					message = read_half.wait() => message,
					_ = close.notified() => {
						let _ = write_half.close().await;
						break;
					}
				};
				let Some(message) = message else { break };
				match message {
					ChannelMsg::Data { data } => {
						if !seen_pid {
							first_line.extend_from_slice(&data);
							let Some(end) = first_line.iter().position(|byte| *byte == b'\n')
							else {
								continue;
							};
							let line = String::from_utf8_lossy(&first_line[..end]).to_string();
							*pid.lock() = line
								.strip_prefix(PID_MARKER)
								.and_then(|pid| pid.trim().parse().ok());
							seen_pid = true;
							let rest = first_line.split_off(end + 1);
							if let Some(out) = stdout.as_mut()
								&& out.write_all(&rest).await.is_err()
							{
								stdout = None;
							}
							continue;
						}
						if let Some(out) = stdout.as_mut()
							&& out.write_all(&data).await.is_err()
						{
							stdout = None;
						}
					}
					ChannelMsg::ExtendedData { data, .. } => {
						if let Some(err) = stderr.as_mut()
							&& err.write_all(&data).await.is_err()
						{
							stderr = None;
						}
					}
					ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status as i32),
					ChannelMsg::Eof => {
						stdout = None;
						stderr = None;
					}
					ChannelMsg::Close => break,
					_ => {}
				}
			}
			drop(stdout);
			drop(stderr);
			let _ = exit_tx.send(Some(code));
		});
	}

	Ok(Process {
		stdin: Some(Box::pin(stdin)),
		stdout: Some(Box::pin(stdout_rx)),
		stderr: Some(Box::pin(stderr_rx)),
		control: Box::new(RemoteProcess {
			host,
			pid,
			exit: exit_rx,
			close,
		}),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn search_output_lines_parse() {
		assert_eq!(
			parse_search_line("./src/a b.ts\x0012:const x = 1;"),
			Some(("src/a b.ts".into(), 11, "const x = 1;"))
		);
		assert_eq!(
			parse_search_line("src/ğ.ts\x003\x00needle: here"),
			Some(("src/ğ.ts".into(), 2, "needle: here"))
		);
		assert_eq!(parse_search_line("no separators"), None);
	}

	#[test]
	fn deleting_root_or_home_is_refused() {
		assert!(check_deletable("/", "/home/u").is_err());
		assert!(check_deletable("/home/u/", "/home/u").is_err());
		assert!(check_deletable("relative", "/home/u").is_err());
		assert!(check_deletable("/home/u/project/old", "/home/u").is_ok());
	}
}
