//! The local disk.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context as _;
use parking_lot::Mutex;

use super::process::{CommandSpec, Process, ProcessControl};
use super::{BoxFuture, DirEntry, FileSystem, Metadata, WriteOutcome, system_time_ns};
use crate::location::PathFlavor;
use crate::runtime;
use crate::search::{SearchMatch, SearchQuery};

/// The local file system.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalFs;

impl LocalFs {
	pub fn new() -> Self {
		Self
	}
}

fn metadata_of(path: &Path) -> std::io::Result<Metadata> {
	let link = std::fs::symlink_metadata(path)?;
	let meta = if link.file_type().is_symlink() {
		std::fs::metadata(path)?
	} else {
		link.clone()
	};
	Ok(Metadata {
		is_dir: meta.is_dir(),
		is_file: meta.is_file(),
		is_symlink: link.file_type().is_symlink(),
		len: meta.len(),
		modified_ns: meta.modified().ok().map(system_time_ns),
		mode: unix_mode(&meta),
		readonly: meta.permissions().readonly(),
	})
}

#[cfg(unix)]
fn unix_mode(meta: &std::fs::Metadata) -> Option<u32> {
	use std::os::unix::fs::PermissionsExt;
	Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn unix_mode(_: &std::fs::Metadata) -> Option<u32> {
	None
}

#[cfg(unix)]
fn hard_link_count(meta: &std::fs::Metadata) -> u64 {
	use std::os::unix::fs::MetadataExt;
	meta.nlink()
}

#[cfg(not(unix))]
fn hard_link_count(_: &std::fs::Metadata) -> u64 {
	1
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_path_for(target: &Path) -> PathBuf {
	let name = target
		.file_name()
		.map(|n| n.to_string_lossy().into_owned())
		.unwrap_or_else(|| "file".into());
	let unique = format!(
		".{name}.rubric-{}-{}.tmp",
		std::process::id(),
		TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
	);
	target.with_file_name(unique)
}

/// Writes `data` to `path` safely. See [`FileSystem::write`].
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> anyhow::Result<WriteOutcome> {
	use std::io::Write;

	// Follow symbolic links so the link itself is kept.
	let target = match std::fs::symlink_metadata(path) {
		Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path)
			.with_context(|| format!("cannot resolve the link {}", path.display()))?,
		_ => path.to_path_buf(),
	};
	let existing = std::fs::metadata(&target).ok();
	if let Some(meta) = &existing {
		if meta.is_dir() {
			anyhow::bail!("{} is a folder", target.display());
		}
		if meta.permissions().readonly() {
			anyhow::bail!("{} is read-only on disk", target.display());
		}
	}

	// Several hard links share the file: a rename would split them, so write
	// in place instead.
	if existing.as_ref().is_some_and(|m| hard_link_count(m) > 1) {
		let mut file = std::fs::OpenOptions::new()
			.write(true)
			.truncate(true)
			.open(&target)?;
		file.write_all(data)?;
		file.sync_all()?;
		return Ok(WriteOutcome {
			metadata: metadata_of(&target)?,
			in_place: true,
		});
	}

	let temp = temp_path_for(&target);
	let result = (|| -> anyhow::Result<()> {
		let mut file = std::fs::OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&temp)
			.with_context(|| {
				format!(
					"cannot create a temporary file next to {}",
					target.display()
				)
			})?;
		file.write_all(data)?;
		file.sync_all()?;
		drop(file);
		if let Some(meta) = &existing {
			std::fs::set_permissions(&temp, meta.permissions())?;
		}
		std::fs::rename(&temp, &target)?;
		Ok(())
	})();
	match result {
		Ok(()) => Ok(WriteOutcome {
			metadata: metadata_of(&target)?,
			in_place: false,
		}),
		Err(error) => {
			let _ = std::fs::remove_file(&temp);
			// Windows refuses the rename while another program holds the file
			// open without delete sharing. Fall back to writing in place.
			if cfg!(windows) && existing.is_some() {
				let mut file = std::fs::OpenOptions::new()
					.write(true)
					.truncate(true)
					.open(&target)
					.with_context(|| format!("{error:#}"))?;
				file.write_all(data)?;
				file.sync_all()?;
				return Ok(WriteOutcome {
					metadata: metadata_of(&target)?,
					in_place: true,
				});
			}
			Err(error)
		}
	}
}

fn list_dir(dir: &Path) -> anyhow::Result<Vec<DirEntry>> {
	let mut entries = Vec::new();
	for entry in std::fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))? {
		let entry = entry?;
		let file_type = entry.file_type()?;
		let is_symlink = file_type.is_symlink();
		let is_dir = if is_symlink {
			std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir())
		} else {
			file_type.is_dir()
		};
		entries.push(DirEntry {
			name: entry.file_name().to_string_lossy().into_owned(),
			path: entry.path().to_string_lossy().into_owned(),
			is_dir,
			is_symlink,
		});
	}
	sort_entries(&mut entries);
	Ok(entries)
}

/// Folders first, then by name, case insensitive.
pub fn sort_entries(entries: &mut [DirEntry]) {
	entries.sort_by(|a, b| {
		b.is_dir
			.cmp(&a.is_dir)
			.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
			.then_with(|| a.name.cmp(&b.name))
	});
}

/// Finds `program` in `extra` folders, then on `PATH`, honoring `PATHEXT`
/// on Windows (so `npm` finds `npm.cmd`).
fn resolve_program(program: &str, extra: &[String]) -> Option<PathBuf> {
	let path = Path::new(program);
	if path.components().count() > 1 {
		return Some(path.to_path_buf());
	}
	let mut dirs: Vec<PathBuf> = extra.iter().map(PathBuf::from).collect();
	if let Some(paths) = std::env::var_os("PATH") {
		dirs.extend(std::env::split_paths(&paths));
	}
	let extensions: Vec<String> = if cfg!(windows) {
		std::env::var("PATHEXT")
			.unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
			.split(';')
			.filter(|e| !e.is_empty())
			.map(|e| e.to_ascii_lowercase())
			.collect()
	} else {
		Vec::new()
	};
	for dir in dirs {
		let candidate = dir.join(program);
		if cfg!(windows) {
			if Path::new(program).extension().is_some() && candidate.is_file() {
				return Some(candidate);
			}
			for ext in &extensions {
				let with_ext = dir.join(format!("{program}{ext}"));
				if with_ext.is_file() {
					return Some(with_ext);
				}
			}
		} else if candidate.is_file() {
			return Some(candidate);
		}
	}
	None
}

/// Whether `program` can be found for a local spawn.
pub fn local_program_exists(program: &str, extra: &[String]) -> bool {
	resolve_program(program, extra).is_some()
}

struct LocalProcess {
	child: Arc<tokio::sync::Mutex<tokio::process::Child>>,
	pid: Option<u32>,
	exited: Mutex<Option<Option<i32>>>,
}

impl ProcessControl for Arc<LocalProcess> {
	fn kill_tree(&self) -> BoxFuture<()> {
		let this = self.clone();
		runtime::spawn(async move {
			if let Some(pid) = this.pid {
				kill_tree(pid).await;
			}
			let mut child = this.child.lock().await;
			let _ = child.start_kill();
			Ok(())
		})
	}

	fn wait(&self) -> BoxFuture<Option<i32>> {
		let this = self.clone();
		runtime::spawn(async move {
			if let Some(code) = *this.exited.lock() {
				return Ok(code);
			}
			let status = this.child.lock().await.wait().await?;
			let code = status.code();
			*this.exited.lock() = Some(code);
			Ok(code)
		})
	}
}

#[cfg(windows)]
async fn kill_tree(pid: u32) {
	let mut command = tokio::process::Command::new("taskkill");
	command
		.args(["/PID", &pid.to_string(), "/T", "/F"])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.creation_flags(CREATE_NO_WINDOW);
	let _ = command.status().await;
}

#[cfg(unix)]
async fn kill_tree(pid: u32) {
	// The child leads its own process group (see `spawn`).
	let _ = tokio::process::Command::new("kill")
		.args(["-KILL", "--", &format!("-{pid}")])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.await;
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn spawn_local(spec: CommandSpec) -> anyhow::Result<Process> {
	let program = resolve_program(&spec.program, &spec.extra_path)
		.ok_or_else(|| anyhow::anyhow!("`{}` was not found on PATH", spec.program))?;
	let mut command = tokio::process::Command::new(&program);
	command
		.args(&spec.args)
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.kill_on_drop(true);
	if let Some(cwd) = &spec.cwd {
		command.current_dir(cwd);
	}
	for (key, value) in &spec.env {
		command.env(key, value);
	}
	if !spec.extra_path.is_empty() {
		let mut paths: Vec<PathBuf> = spec.extra_path.iter().map(PathBuf::from).collect();
		if let Some(existing) = std::env::var_os("PATH") {
			paths.extend(std::env::split_paths(&existing));
		}
		if let Ok(joined) = std::env::join_paths(paths) {
			command.env("PATH", joined);
		}
	}
	#[cfg(windows)]
	command.creation_flags(CREATE_NO_WINDOW);
	#[cfg(unix)]
	command.process_group(0);

	let mut child = command
		.spawn()
		.with_context(|| format!("cannot start {}", program.display()))?;
	let stdin = child
		.stdin
		.take()
		.map(|s| Box::pin(s) as super::process::Writer);
	let stdout = child
		.stdout
		.take()
		.map(|s| Box::pin(s) as super::process::Reader);
	let stderr = child
		.stderr
		.take()
		.map(|s| Box::pin(s) as super::process::Reader);
	let pid = child.id();
	let control = Arc::new(LocalProcess {
		child: Arc::new(tokio::sync::Mutex::new(child)),
		pid,
		exited: Mutex::new(None),
	});
	Ok(Process {
		stdin,
		stdout,
		stderr,
		control: Box::new(control),
	})
}

impl FileSystem for LocalFs {
	fn flavor(&self) -> PathFlavor {
		PathFlavor::native()
	}

	fn list(&self, dir: &str) -> BoxFuture<Vec<DirEntry>> {
		let dir = PathBuf::from(dir);
		runtime::spawn_blocking(move || list_dir(&dir))
	}

	fn stat(&self, path: &str) -> BoxFuture<Metadata> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || {
			metadata_of(&path).with_context(|| format!("cannot read {}", path.display()))
		})
	}

	fn exists(&self, path: &str) -> BoxFuture<bool> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || Ok(std::fs::symlink_metadata(&path).is_ok()))
	}

	fn read(&self, path: &str) -> BoxFuture<Vec<u8>> {
		let path = PathBuf::from(path);
		runtime::spawn(async move {
			tokio::fs::read(&path)
				.await
				.with_context(|| format!("cannot read {}", path.display()))
		})
	}

	fn write(&self, path: &str, data: Vec<u8>) -> BoxFuture<WriteOutcome> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || write_atomic(&path, &data))
	}

	fn rename(&self, from: &str, to: &str) -> BoxFuture<()> {
		let (from, to) = (PathBuf::from(from), PathBuf::from(to));
		runtime::spawn_blocking(move || {
			// A case-only rename on a case-insensitive disk points at itself.
			let same_file = std::fs::canonicalize(&from).ok().is_some()
				&& std::fs::canonicalize(&from).ok() == std::fs::canonicalize(&to).ok();
			if !same_file && std::fs::symlink_metadata(&to).is_ok() {
				anyhow::bail!("{} already exists", to.display());
			}
			std::fs::rename(&from, &to).with_context(|| format!("cannot rename {}", from.display()))
		})
	}

	fn create_file(&self, path: &str) -> BoxFuture<()> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || {
			std::fs::OpenOptions::new()
				.write(true)
				.create_new(true)
				.open(&path)
				.with_context(|| format!("cannot create {}", path.display()))?;
			Ok(())
		})
	}

	fn create_dir(&self, path: &str) -> BoxFuture<()> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || {
			std::fs::create_dir(&path).with_context(|| format!("cannot create {}", path.display()))
		})
	}

	fn delete(&self, path: &str) -> BoxFuture<()> {
		let path = PathBuf::from(path);
		runtime::spawn_blocking(move || {
			trash::delete(&path)
				.with_context(|| format!("cannot move {} to the trash", path.display()))
		})
	}

	fn deletes_to_trash(&self) -> bool {
		true
	}

	fn search(&self, root: &str, query: SearchQuery) -> BoxFuture<Vec<SearchMatch>> {
		let root = PathBuf::from(root);
		runtime::spawn_blocking(move || crate::search::search_local(&root, &query))
	}

	fn files(&self, root: &str, limit: usize) -> BoxFuture<Vec<String>> {
		let root = PathBuf::from(root);
		runtime::spawn_blocking(move || Ok(crate::search::files_local(&root, limit)))
	}

	fn spawn(&self, command: CommandSpec) -> BoxFuture<Process> {
		// Spawned inside the runtime so the child's pipes belong to its reactor.
		runtime::spawn(async move { spawn_local(command) })
	}

	fn home_dir(&self) -> BoxFuture<String> {
		Box::pin(async {
			dirs::home_dir()
				.map(|p| p.to_string_lossy().into_owned())
				.ok_or_else(|| anyhow::anyhow!("no home folder"))
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use tokio::io::{AsyncReadExt, AsyncWriteExt};

	fn block<T>(future: BoxFuture<T>) -> anyhow::Result<T> {
		crate::runtime::handle().block_on(future)
	}

	#[test]
	fn write_replaces_contents_and_leaves_no_temp_files() {
		let dir = tempfile::tempdir().unwrap();
		let file = dir.path().join("şehir dosyası.txt");
		std::fs::write(&file, "old").unwrap();
		let fs = LocalFs::new();
		let outcome = block(fs.write(file.to_str().unwrap(), b"new contents".to_vec())).unwrap();
		assert!(!outcome.in_place);
		assert_eq!(outcome.metadata.len, 12);
		assert_eq!(std::fs::read_to_string(&file).unwrap(), "new contents");
		let leftovers: Vec<_> = std::fs::read_dir(dir.path())
			.unwrap()
			.map(|e| e.unwrap().file_name())
			.collect();
		assert_eq!(leftovers.len(), 1, "{leftovers:?}");
	}

	#[test]
	fn write_creates_missing_files_and_refuses_read_only_ones() {
		let dir = tempfile::tempdir().unwrap();
		let fs = LocalFs::new();
		let new = dir.path().join("new.txt");
		block(fs.write(new.to_str().unwrap(), b"x".to_vec())).unwrap();
		assert_eq!(std::fs::read(&new).unwrap(), b"x");

		let locked = dir.path().join("locked.txt");
		std::fs::write(&locked, "keep").unwrap();
		let mut perms = std::fs::metadata(&locked).unwrap().permissions();
		perms.set_readonly(true);
		std::fs::set_permissions(&locked, perms.clone()).unwrap();
		assert!(block(fs.write(locked.to_str().unwrap(), b"lost".to_vec())).is_err());
		assert_eq!(std::fs::read_to_string(&locked).unwrap(), "keep");
		#[allow(clippy::permissions_set_readonly_false)]
		perms.set_readonly(false);
		std::fs::set_permissions(&locked, perms).unwrap();
	}

	#[cfg(unix)]
	#[test]
	fn write_keeps_permissions_symlinks_and_hard_links() {
		use std::os::unix::fs::PermissionsExt;
		let dir = tempfile::tempdir().unwrap();
		let fs = LocalFs::new();
		let script = dir.path().join("run.sh");
		std::fs::write(&script, "#!/bin/sh\n").unwrap();
		std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
		let link = dir.path().join("link.sh");
		std::os::unix::fs::symlink(&script, &link).unwrap();
		block(fs.write(link.to_str().unwrap(), b"#!/bin/sh\necho hi\n".to_vec())).unwrap();
		assert!(
			std::fs::symlink_metadata(&link)
				.unwrap()
				.file_type()
				.is_symlink()
		);
		assert_eq!(
			std::fs::read_to_string(&script).unwrap(),
			"#!/bin/sh\necho hi\n"
		);
		let mode = std::fs::metadata(&script).unwrap().permissions().mode() & 0o777;
		assert_eq!(mode, 0o750);

		let hard = dir.path().join("hard.sh");
		std::fs::hard_link(&script, &hard).unwrap();
		let outcome = block(fs.write(script.to_str().unwrap(), b"shared".to_vec())).unwrap();
		assert!(outcome.in_place);
		assert_eq!(std::fs::read_to_string(&hard).unwrap(), "shared");
	}

	#[cfg(windows)]
	#[test]
	fn write_through_a_symlink_keeps_the_link_when_links_are_allowed() {
		let dir = tempfile::tempdir().unwrap();
		let fs = LocalFs::new();
		let target = dir.path().join("target.txt");
		std::fs::write(&target, "one").unwrap();
		let link = dir.path().join("link.txt");
		// Creating symlinks needs Developer Mode or admin rights on Windows.
		if std::os::windows::fs::symlink_file(&target, &link).is_err() {
			eprintln!("skipped: this account cannot create symbolic links");
			return;
		}
		block(fs.write(link.to_str().unwrap(), b"two".to_vec())).unwrap();
		assert!(
			std::fs::symlink_metadata(&link)
				.unwrap()
				.file_type()
				.is_symlink()
		);
		assert_eq!(std::fs::read_to_string(&target).unwrap(), "two");
	}

	#[test]
	fn list_sorts_folders_first_and_rename_refuses_to_overwrite() {
		let dir = tempfile::tempdir().unwrap();
		let fs = LocalFs::new();
		let root = dir.path().to_str().unwrap().to_string();
		std::fs::write(dir.path().join("b.txt"), "").unwrap();
		std::fs::write(dir.path().join("A.txt"), "").unwrap();
		std::fs::create_dir(dir.path().join("zdir")).unwrap();
		let names: Vec<_> = block(fs.list(&root))
			.unwrap()
			.into_iter()
			.map(|e| e.name)
			.collect();
		assert_eq!(names, vec!["zdir", "A.txt", "b.txt"]);

		let a = dir.path().join("A.txt");
		let b = dir.path().join("b.txt");
		assert!(block(fs.rename(a.to_str().unwrap(), b.to_str().unwrap())).is_err());
		let c = dir.path().join("ç.txt");
		block(fs.rename(a.to_str().unwrap(), c.to_str().unwrap())).unwrap();
		assert!(c.exists() && !a.exists());

		assert!(block(fs.create_file(b.to_str().unwrap())).is_err());
		block(fs.create_dir(dir.path().join("new").to_str().unwrap())).unwrap();
		assert!(block(fs.exists(dir.path().join("new").to_str().unwrap())).unwrap());
	}

	#[test]
	fn spawn_pipes_stdio_and_kill_tree_stops_it() {
		let fs = LocalFs::new();
		let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
			("cmd", vec!["/C", "more"])
		} else {
			("cat", vec![])
		};
		let mut process = block(fs.spawn(CommandSpec::new(program).args(args))).unwrap();
		let mut stdin = process.stdin.take().unwrap();
		let mut stdout = process.stdout.take().unwrap();
		let received = block(runtime::spawn(async move {
			stdin.write_all("merhaba ğüş\n".as_bytes()).await?;
			stdin.flush().await?;
			drop(stdin);
			let mut out = String::new();
			stdout.read_to_string(&mut out).await?;
			Ok(out)
		}))
		.unwrap();
		assert!(received.contains("merhaba"), "{received:?}");
		block(process.control.wait()).unwrap();

		let sleeper = if cfg!(windows) {
			CommandSpec::new("ping").args(["-n", "30", "127.0.0.1"])
		} else {
			CommandSpec::new("sleep").arg("30")
		};
		let process = block(fs.spawn(sleeper)).unwrap();
		let started = std::time::Instant::now();
		block(process.control.kill_tree()).unwrap();
		block(process.control.wait()).unwrap();
		assert!(started.elapsed() < std::time::Duration::from_secs(10));
	}

	#[test]
	fn missing_programs_are_reported() {
		let fs = LocalFs::new();
		let error = block(fs.spawn(CommandSpec::new("rubric-no-such-tool")))
			.err()
			.unwrap();
		assert!(error.to_string().contains("not found"), "{error}");
		assert!(!local_program_exists("rubric-no-such-tool", &[]));
	}
}
