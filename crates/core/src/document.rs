//! Opening and saving documents safely: encoding, line endings and the
//! final newline are kept, and a save never overwrites changes made on disk
//! since the file was opened unless the caller says so.
use std::sync::Arc;

use anyhow::{Context as _, bail};
use sha2::{Digest, Sha256};

use crate::fs::{FileSystem, Metadata};
use crate::text::{self, Decoded, TextFormat};

/// Files larger than this do not open.
pub const MAX_OPEN_BYTES: u64 = 64 * 1024 * 1024;

/// What a document knows about the file on disk at the last open or save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskState {
	pub len: u64,
	pub modified_ns: Option<i128>,
	pub sha256: [u8; 32],
}

impl DiskState {
	pub fn of(bytes: &[u8], metadata: &Metadata) -> Self {
		Self {
			len: bytes.len() as u64,
			modified_ns: metadata.modified_ns,
			sha256: Sha256::digest(bytes).into(),
		}
	}
}

/// A text file read from disk.
#[derive(Clone, Debug)]
pub struct OpenedText {
	/// The text with `\n` line endings.
	pub text: String,
	pub format: TextFormat,
	/// Why the file cannot be saved, when it cannot.
	pub read_only: Option<String>,
	pub disk: DiskState,
}

#[derive(Clone, Debug)]
pub enum Opened {
	Text(OpenedText),
	/// Not a text file. It is not opened.
	Binary,
	/// Larger than [`MAX_OPEN_BYTES`].
	TooLarge(u64),
}

/// Reads and decodes a file.
pub async fn open(fs: Arc<dyn FileSystem>, path: String) -> anyhow::Result<Opened> {
	let metadata = fs.stat(&path).await?;
	if metadata.is_dir {
		bail!("{path} is a folder");
	}
	if metadata.len > MAX_OPEN_BYTES {
		return Ok(Opened::TooLarge(metadata.len));
	}
	let bytes = fs.read(&path).await?;
	let disk = DiskState::of(&bytes, &metadata);
	Ok(match text::decode(&bytes) {
		Decoded::Binary => Opened::Binary,
		Decoded::Text {
			text,
			format,
			read_only,
		} => {
			let read_only = read_only.or_else(|| {
				metadata
					.readonly
					.then(|| "The file is read-only on disk.".to_string())
			});
			Opened::Text(OpenedText {
				text,
				format,
				read_only,
				disk,
			})
		}
	})
}

/// How the file on disk compares with what the document last saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskChange {
	Unchanged,
	/// The contents differ.
	Modified,
	Deleted,
}

/// Checks whether the file changed on disk since `known`. A changed
/// modification time alone does not count when the contents are the same.
pub async fn check(
	fs: Arc<dyn FileSystem>,
	path: String,
	known: DiskState,
) -> anyhow::Result<DiskChange> {
	if !fs.exists(&path).await? {
		return Ok(DiskChange::Deleted);
	}
	let metadata = fs.stat(&path).await?;
	if metadata.len == known.len
		&& metadata.modified_ns.is_some()
		&& metadata.modified_ns == known.modified_ns
	{
		return Ok(DiskChange::Unchanged);
	}
	if metadata.len != known.len {
		return Ok(DiskChange::Modified);
	}
	let bytes = fs.read(&path).await?;
	let sha256: [u8; 32] = Sha256::digest(&bytes).into();
	Ok(if sha256 == known.sha256 {
		DiskChange::Unchanged
	} else {
		DiskChange::Modified
	})
}

#[derive(Clone, Debug)]
pub enum SaveResult {
	Saved {
		disk: DiskState,
		/// The save could not go through a temporary file (for example to
		/// keep hard links).
		in_place: bool,
	},
	/// The file changed on disk since it was opened. Nothing was written.
	Conflict(DiskChange),
}

/// Saves `text` (with `\n` line endings) in the file's original format.
///
/// With `known` set, the save is refused when the file changed on disk since
/// then; pass `None` to overwrite anyway (after asking the user) or for a new
/// file.
pub async fn save(
	fs: Arc<dyn FileSystem>,
	path: String,
	text: String,
	format: TextFormat,
	known: Option<DiskState>,
) -> anyhow::Result<SaveResult> {
	if let Some(known) = known {
		let change = check(fs.clone(), path.clone(), known).await?;
		if change != DiskChange::Unchanged {
			return Ok(SaveResult::Conflict(change));
		}
	}
	let bytes = text::encode(&text, &format).context("cannot save in this encoding")?;
	let outcome = fs.write(&path, bytes.clone()).await?;
	Ok(SaveResult::Saved {
		disk: DiskState::of(&bytes, &outcome.metadata),
		in_place: outcome.in_place,
	})
}

/// How a file indents, guessed from its lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indentation {
	pub hard_tabs: bool,
	/// Only meaningful for spaces.
	pub width: usize,
}

/// Guesses the indentation of a text from its first lines. `None` when the
/// text has no indented lines.
pub fn detect_indentation(text: &str) -> Option<Indentation> {
	let mut tabs = 0usize;
	let mut spaces = 0usize;
	let mut widths = [0usize; 9];
	let mut previous = 0usize;
	for line in text.lines().take(2000) {
		if line.trim().is_empty() {
			continue;
		}
		if line.starts_with('\t') {
			tabs += 1;
			continue;
		}
		let indent = line.len() - line.trim_start_matches(' ').len();
		if indent > 0 && line[indent..].starts_with(|c: char| !c.is_whitespace()) {
			spaces += 1;
		}
		if indent != previous {
			let step = indent.abs_diff(previous);
			if (1..=8).contains(&step) {
				widths[step] += 1;
			}
		}
		previous = indent;
	}
	if tabs == 0 && spaces == 0 {
		return None;
	}
	if tabs > spaces {
		return Some(Indentation {
			hard_tabs: true,
			width: 4,
		});
	}
	let width = [2, 4, 8, 3]
		.into_iter()
		.max_by_key(|width| widths[*width])
		.filter(|width| widths[*width] > 0)
		.unwrap_or(4);
	Some(Indentation {
		hard_tabs: false,
		width,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::fs::LocalFs;
	use crate::runtime;
	use crate::text::{Encoding, LineEnding};

	fn local() -> Arc<dyn FileSystem> {
		Arc::new(LocalFs::new())
	}

	fn path(dir: &tempfile::TempDir, name: &str) -> String {
		dir.path().join(name).to_string_lossy().into_owned()
	}

	#[test]
	fn open_and_save_keep_bom_crlf_and_missing_final_newline() {
		let dir = tempfile::tempdir().unwrap();
		let file = path(&dir, "bom crlf ş.txt");
		std::fs::write(&file, b"\xEF\xBB\xBFbir\r\niki").unwrap();
		runtime::handle().block_on(async {
			let Opened::Text(opened) = open(local(), file.clone()).await.unwrap() else {
				panic!("expected text");
			};
			assert_eq!(opened.text, "bir\niki");
			assert_eq!(opened.format.encoding, Encoding::Utf8Bom);
			assert_eq!(opened.format.line_ending, LineEnding::CrLf);
			let result = save(
				local(),
				file.clone(),
				"bir\niki\nüç".into(),
				opened.format.clone(),
				Some(opened.disk.clone()),
			)
			.await
			.unwrap();
			assert!(matches!(result, SaveResult::Saved { .. }));
		});
		assert_eq!(
			std::fs::read(&file).unwrap(),
			"\u{feff}bir\r\niki\r\nüç".as_bytes()
		);
	}

	#[test]
	fn save_refuses_when_the_file_changed_on_disk() {
		let dir = tempfile::tempdir().unwrap();
		let file = path(&dir, "a.txt");
		std::fs::write(&file, "one\n").unwrap();
		runtime::handle().block_on(async {
			let Opened::Text(opened) = open(local(), file.clone()).await.unwrap() else {
				panic!("expected text");
			};
			std::fs::write(&file, "someone else\n").unwrap();
			let result = save(
				local(),
				file.clone(),
				"mine\n".into(),
				opened.format.clone(),
				Some(opened.disk.clone()),
			)
			.await
			.unwrap();
			assert!(matches!(result, SaveResult::Conflict(DiskChange::Modified)));
			assert_eq!(std::fs::read_to_string(&file).unwrap(), "someone else\n");

			// The user chose to overwrite.
			let result = save(local(), file.clone(), "mine\n".into(), opened.format, None)
				.await
				.unwrap();
			assert!(matches!(result, SaveResult::Saved { .. }));
		});
		assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine\n");
	}

	#[test]
	fn deleted_file_is_a_conflict_and_touch_is_not() {
		let dir = tempfile::tempdir().unwrap();
		let file = path(&dir, "a.txt");
		std::fs::write(&file, "same\n").unwrap();
		runtime::handle().block_on(async {
			let Opened::Text(opened) = open(local(), file.clone()).await.unwrap() else {
				panic!("expected text");
			};
			// Same contents written again: a new modification time only.
			std::thread::sleep(std::time::Duration::from_millis(20));
			std::fs::write(&file, "same\n").unwrap();
			assert_eq!(
				check(local(), file.clone(), opened.disk.clone())
					.await
					.unwrap(),
				DiskChange::Unchanged
			);
			std::fs::remove_file(&file).unwrap();
			assert_eq!(
				check(local(), file.clone(), opened.disk).await.unwrap(),
				DiskChange::Deleted
			);
		});
	}

	#[test]
	fn binary_and_read_only_files() {
		let dir = tempfile::tempdir().unwrap();
		let binary = path(&dir, "image.png");
		std::fs::write(&binary, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
		let latin1 = path(&dir, "latin1.txt");
		std::fs::write(&latin1, b"caf\xe9\n").unwrap();
		runtime::handle().block_on(async {
			assert!(matches!(
				open(local(), binary).await.unwrap(),
				Opened::Binary
			));
			let Opened::Text(opened) = open(local(), latin1).await.unwrap() else {
				panic!("expected text");
			};
			assert!(opened.read_only.is_some());
		});
	}

	#[test]
	fn indentation_is_guessed() {
		assert_eq!(detect_indentation("a\nb\n"), None);
		assert_eq!(
			detect_indentation("fn a() {\n\tb();\n\tif x {\n\t\tc();\n\t}\n}\n"),
			Some(Indentation {
				hard_tabs: true,
				width: 4
			})
		);
		assert_eq!(
			detect_indentation("a:\n  b:\n    c: 1\n  d: 2\n"),
			Some(Indentation {
				hard_tabs: false,
				width: 2
			})
		);
		assert_eq!(
			detect_indentation("def a():\n    if b:\n        c()\n    d()\n"),
			Some(Indentation {
				hard_tabs: false,
				width: 4
			})
		);
	}
}
