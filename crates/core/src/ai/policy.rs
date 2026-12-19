//! Which files may be sent to a completion endpoint.
//!
//! Never sent: `.env` files, private keys and other credential files, files
//! in credential folders, files git ignores, files matching the user's
//! exclude patterns, and any text that contains a private key.
use std::path::Path;

use anyhow::{Context as _, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::fs::FileSystem;
use crate::location::Location;

pub struct Policy {
	user: GlobSet,
}

/// File names that hold credentials.
fn is_secret_name(name: &str) -> bool {
	let lower = name.to_ascii_lowercase();
	if lower == ".env" || lower.starts_with(".env.") || lower.ends_with(".env") {
		return true;
	}
	if matches!(
		lower.as_str(),
		".npmrc"
			| ".pypirc"
			| ".netrc"
			| "_netrc"
			| ".git-credentials"
			| "credentials"
			| "credentials.json"
			| "authorized_keys"
			| "known_hosts"
	) {
		return true;
	}
	// SSH keys: id_rsa, id_ed25519, id_ecdsa_sk and so on, but not .pub.
	if lower.starts_with("id_") && !lower.ends_with(".pub") {
		return true;
	}
	let extension = lower
		.rsplit_once('.')
		.map(|(_, ext)| ext)
		.unwrap_or_default();
	matches!(
		extension,
		"pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "ppk" | "asc" | "gpg" | "kdbx"
	)
}

/// Folders whose files are never sent.
const SECRET_FOLDERS: &[&str] = &[".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker"];

/// Whether `text` holds a private key.
pub fn contains_secret(text: &str) -> bool {
	text.contains("PRIVATE KEY-----") || text.contains("PRIVATE KEY BLOCK-----")
}

impl Policy {
	/// `patterns` are globs matched against the path relative to the project
	/// folder and against the file name.
	pub fn new(patterns: &[String]) -> Result<Self> {
		let mut builder = GlobSetBuilder::new();
		for pattern in patterns {
			let glob = GlobBuilder::new(pattern)
				.case_insensitive(cfg!(windows))
				.build()
				.with_context(|| format!("ai.exclude pattern {pattern:?} is invalid"))?;
			builder.add(glob);
		}
		Ok(Self {
			user: builder.build()?,
		})
	}

	/// Whether the file at `file` may be sent. `project` is the opened
	/// folder, for the user's patterns.
	pub async fn allows(
		&self,
		fs: &dyn FileSystem,
		file: &Location,
		project: Option<&Location>,
	) -> bool {
		let Some(name) = file.file_name() else {
			return false;
		};
		if is_secret_name(name) {
			return false;
		}
		let mut dir = file.parent();
		while let Some(current) = dir {
			if current.file_name().is_some_and(|name| {
				SECRET_FOLDERS
					.iter()
					.any(|folder| name.eq_ignore_ascii_case(folder))
			}) {
				return false;
			}
			dir = current.parent();
		}
		if !self.user.is_empty() {
			let relative = project.and_then(|project| file.relative_to(project));
			if self.user.is_match(name)
				|| relative.is_some_and(|relative| self.user.is_match(relative))
			{
				return false;
			}
		}
		!is_git_ignored(fs, file).await
	}
}

/// Whether git ignores `file`, from the `.gitignore` files between the
/// repository root and the file, and `.git/info/exclude`. The user's global
/// excludes file is not read. A file outside a repository is not ignored.
pub async fn is_git_ignored(fs: &dyn FileSystem, file: &Location) -> bool {
	// Folders from the file's up to the repository root.
	let mut folders = Vec::new();
	let mut dir = file.parent();
	let mut repository = None;
	while let Some(current) = dir {
		if folders.len() > 64 {
			break;
		}
		folders.push(current.clone());
		if fs
			.exists(current.join(".git").path())
			.await
			.unwrap_or(false)
		{
			repository = Some(current.clone());
			break;
		}
		dir = current.parent();
	}
	let Some(repository) = repository else {
		return false;
	};
	// Deepest first: a nearer .gitignore overrides the ones above it.
	for folder in &folders {
		let mut sources = vec![folder.join(".gitignore")];
		if folder == &repository {
			sources.push(repository.join(".git").join("info").join("exclude"));
		}
		let mut builder = GitignoreBuilder::new("");
		let mut any = false;
		for source in sources {
			let Ok(bytes) = fs.read(source.path()).await else {
				continue;
			};
			for line in String::from_utf8_lossy(&bytes).lines() {
				if builder.add_line(None, line).is_ok() {
					any = true;
				}
			}
		}
		if !any {
			continue;
		}
		let Ok(matcher) = builder.build() else {
			continue;
		};
		let Some(relative) = file.relative_to(folder) else {
			continue;
		};
		match matched(&matcher, &relative) {
			Some(true) => return true,
			Some(false) => return false,
			None => {}
		}
	}
	false
}

/// `Some(true)` if ignored, `Some(false)` if explicitly kept.
fn matched(matcher: &Gitignore, relative: &str) -> Option<bool> {
	let result = matcher.matched_path_or_any_parents(Path::new(relative), false);
	if result.is_ignore() {
		Some(true)
	} else if result.is_whitelist() {
		Some(false)
	} else {
		None
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::fs::LocalFs;
	use crate::runtime;

	#[test]
	fn credential_files_are_never_sent() {
		for name in [
			".env",
			".env.local",
			"production.env",
			"id_rsa",
			"id_ed25519",
			"server.pem",
			"tls.KEY",
			"cert.p12",
			".npmrc",
			".git-credentials",
		] {
			assert!(is_secret_name(name), "{name}");
		}
		for name in [
			"id_rsa.pub",
			"main.rs",
			"env.ts",
			"environment.ts",
			"keys.ts",
			"README.md",
		] {
			assert!(!is_secret_name(name), "{name}");
		}
		assert!(contains_secret(
			"x\n-----BEGIN OPENSSH PRIVATE KEY-----\nabc"
		));
		assert!(!contains_secret("const key = process.env.KEY;"));
	}

	#[test]
	fn gitignored_files_secret_folders_and_user_patterns_are_not_sent() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path().join("proje ğ");
		std::fs::create_dir_all(root.join(".git/info")).unwrap();
		std::fs::create_dir_all(root.join("src/gen")).unwrap();
		std::fs::create_dir_all(root.join("dist")).unwrap();
		std::fs::create_dir_all(root.join("conf/.ssh")).unwrap();
		std::fs::write(root.join(".gitignore"), "dist/\n*.log\n!keep.log\n").unwrap();
		std::fs::write(root.join("src/.gitignore"), "gen/\n").unwrap();
		std::fs::write(root.join(".git/info/exclude"), "local.ts\n").unwrap();
		let fs = LocalFs::new();
		let policy = Policy::new(&["secret/**".into(), "*.generated.ts".into()]).unwrap();
		let project = Location::local(&root);
		let allows = |relative: &str| {
			let file = Location::local(root.join(relative));
			runtime::handle().block_on(policy.allows(&fs, &file, Some(&project)))
		};
		assert!(allows("src/main.ts"));
		assert!(allows("keep.log"));
		assert!(!allows("dist/app.js"));
		assert!(!allows("debug.log"));
		assert!(!allows("src/gen/types.ts"));
		assert!(!allows("local.ts"));
		assert!(!allows("conf/.ssh/config"));
		assert!(!allows("secret/notes.md"));
		assert!(!allows("src/api.generated.ts"));
		assert!(!allows(".env"));

		// Outside a repository nothing is git ignored.
		let plain = tempfile::tempdir().unwrap();
		std::fs::write(plain.path().join(".gitignore"), "*.ts\n").unwrap();
		let file = Location::local(plain.path().join("a.ts"));
		assert!(runtime::handle().block_on(policy.allows(&fs, &file, None)));
	}

	#[test]
	fn a_broken_pattern_is_reported() {
		let err = Policy::new(&["src/[".into()]).err().unwrap();
		assert!(err.to_string().contains("ai.exclude"), "{err}");
	}
}
