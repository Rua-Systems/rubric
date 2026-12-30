//! Where a link or an image of a document points.
use crate::location::{Location, PathFlavor};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
	/// A place in the same document.
	Anchor(String),
	/// A file on the document's host.
	File {
		location: Location,
		/// 1-based, from `#L12`.
		line: Option<usize>,
		anchor: Option<String>,
	},
	/// For the browser or the mail program.
	Web(String),
	/// Not opened, and why.
	Refused(String),
}

/// Decodes `%20` and the like. Invalid sequences stay as written.
pub(super) fn percent_decode(text: &str) -> String {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut index = 0;
	while index < bytes.len() {
		let decoded = (bytes[index] == b'%')
			.then(|| text.get(index + 1..index + 3))
			.flatten()
			.filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
			.and_then(|hex| u8::from_str_radix(hex, 16).ok());
		match decoded {
			Some(byte) => {
				out.push(byte);
				index += 3;
			}
			None => {
				out.push(bytes[index]);
				index += 1;
			}
		}
	}
	String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// The scheme of a URL. A single letter is a Windows drive, not a scheme.
pub(super) fn scheme(url: &str) -> Option<String> {
	let (scheme, _) = url.split_once(':')?;
	let valid = scheme.len() > 1
		&& scheme.starts_with(|c: char| c.is_ascii_alphabetic())
		&& scheme
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
	valid.then(|| scheme.to_ascii_lowercase())
}

/// Resolves a link written in `document`. `root` is the opened folder, which
/// links starting with `/` are relative to, as on GitHub.
pub fn resolve_link(document: Option<&Location>, root: Option<&Location>, url: &str) -> Link {
	let url = url.trim();
	if let Some(scheme) = scheme(url) {
		return match scheme.as_str() {
			"http" | "https" | "mailto" => Link::Web(url.to_string()),
			_ => Link::Refused(format!("Links of the type \"{scheme}:\" are not opened.")),
		};
	}
	let (path, fragment) = match url.split_once('#') {
		Some((path, fragment)) => (path, Some(fragment)),
		None => (url, None),
	};
	let path = path.split('?').next().unwrap_or_default();
	if path.is_empty() {
		return Link::Anchor(fragment.unwrap_or_default().to_string());
	}
	match resolve_path(document, root, path) {
		Ok(location) => {
			let line = fragment.and_then(line_number);
			Link::File {
				location,
				line,
				anchor: fragment
					.filter(|fragment| line.is_none() && !fragment.is_empty())
					.map(str::to_string),
			}
		}
		Err(reason) => Link::Refused(reason),
	}
}

/// The line of `L12`, `L12C3` or `L12-L20`.
fn line_number(fragment: &str) -> Option<usize> {
	let rest = fragment.strip_prefix(['L', 'l'])?;
	let digits = rest.find(|c: char| !c.is_ascii_digit());
	let (number, tail) = rest.split_at(digits.unwrap_or(rest.len()));
	if !(tail.is_empty() || tail.starts_with(['-', 'C'])) {
		return None;
	}
	number.parse().ok().filter(|line| *line > 0)
}

/// Resolves a path written in `document` (percent encoded, without query
/// and fragment) to a file on the document's host.
///
/// Network paths (`\\server\share`) are refused: merely looking at one makes
/// Windows send the user's credentials to that server.
pub fn resolve_path(
	document: Option<&Location>,
	root: Option<&Location>,
	path: &str,
) -> Result<Location, String> {
	let Some(document) = document else {
		return Err("Save the file first; its links are relative to its folder.".into());
	};
	let flavor = document.flavor();
	let mut path = percent_decode(path);
	if path.contains('\0') {
		return Err(format!("\"{path}\" is not a valid path."));
	}
	if flavor == PathFlavor::Windows {
		path = path.replace('\\', "/");
	}
	if path.starts_with("//") {
		return Err("Links to network paths are not opened.".into());
	}

	let bytes = path.as_bytes();
	let drive = flavor == PathFlavor::Windows
		&& bytes.len() >= 3
		&& bytes[0].is_ascii_alphabetic()
		&& &bytes[1..3] == b":/";
	let (base, rest) = if drive {
		(
			Location::new(document.host().clone(), path[..3].replace('/', "\\")),
			&path[3..],
		)
	} else if let Some(rest) = path.strip_prefix('/') {
		match root.filter(|root| document.starts_with(root)) {
			Some(root) => (root.clone(), rest),
			None if flavor == PathFlavor::Posix => {
				(Location::new(document.host().clone(), "/"), rest)
			}
			None => {
				return Err(format!(
					"\"{path}\" is relative to the project; open its folder first."
				));
			}
		}
	} else {
		let folder = document
			.parent()
			.ok_or_else(|| "The file has no folder.".to_string())?;
		(folder, path.as_str())
	};

	let mut location = base;
	for part in rest.split('/') {
		match part {
			"" | "." => {}
			".." => {
				if let Some(parent) = location.parent() {
					location = parent;
				}
			}
			// A colon would name a drive or an alternate data stream.
			part if flavor == PathFlavor::Windows && part.contains(':') => {
				return Err(format!("\"{path}\" is not a valid path."));
			}
			part => location = location.join(part),
		}
	}
	Ok(location)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::location::Host;

	fn remote(path: &str) -> Location {
		Location::new(Host::Ssh("web".into()), path)
	}

	fn file(document: &str, root: Option<&str>, url: &str) -> Link {
		let root = root.map(remote);
		resolve_link(Some(&remote(document)), root.as_ref(), url)
	}

	fn path_of(link: Link) -> String {
		match link {
			Link::File { location, .. } => location.path().to_string(),
			other => panic!("not a file: {other:?}"),
		}
	}

	#[test]
	fn relative_and_root_links() {
		let doc = "/srv/app/docs/a.md";
		assert_eq!(path_of(file(doc, None, "b.md")), "/srv/app/docs/b.md");
		assert_eq!(
			path_of(file(doc, None, "./../src/%C5%9Fehir%20x.rs?raw=1")),
			"/srv/app/src/şehir x.rs"
		);
		assert_eq!(
			path_of(file(doc, Some("/srv/app"), "/README.md")),
			"/srv/app/README.md"
		);
		assert_eq!(path_of(file(doc, None, "/etc/hosts")), "/etc/hosts");
		assert_eq!(path_of(file(doc, None, "../../../../../x")), "/x");
	}

	#[test]
	fn fragments() {
		let doc = "/a/b.md";
		assert_eq!(file(doc, None, "#top"), Link::Anchor("top".into()));
		assert_eq!(
			file(doc, None, "c.rs#L10-L20"),
			Link::File {
				location: remote("/a/c.rs"),
				line: Some(10),
				anchor: None
			}
		);
		assert_eq!(
			file(doc, None, "c.md#lists"),
			Link::File {
				location: remote("/a/c.md"),
				line: None,
				anchor: Some("lists".into())
			}
		);
	}

	#[test]
	fn only_known_schemes_leave_the_editor() {
		for web in ["https://a.b/c", "HTTP://a.b", "mailto:a@b.c"] {
			assert!(matches!(file("/a.md", None, web), Link::Web(_)), "{web}");
		}
		for refused in [
			"file:///etc/passwd",
			"javascript:alert(1)",
			"ms-settings:display",
			"vscode://x",
			"//server/share/x.png",
			"%2F%2Fserver/share",
		] {
			assert!(
				matches!(file("/a.md", None, refused), Link::Refused(_)),
				"{refused}"
			);
		}
		assert!(matches!(resolve_link(None, None, "b.md"), Link::Refused(_)));
	}

	#[cfg(windows)]
	#[test]
	fn windows_links() {
		let doc = Location::local(r"C:\work\docs\a.md");
		let root = Location::local(r"C:\work");
		let path =
			|url: &str| resolve_path(Some(&doc), Some(&root), url).map(|l| l.path().to_string());
		assert_eq!(path("img/a.png").unwrap(), r"C:\work\docs\img\a.png");
		assert_eq!(path(r"..\b.md").unwrap(), r"C:\work\b.md");
		assert_eq!(path("/b.md").unwrap(), r"C:\work\b.md");
		assert_eq!(path("D:/x/y.png").unwrap(), r"D:\x\y.png");
		for refused in [
			r"\\server\share\a.png",
			"%5C%5Cserver/share/a.png",
			"/\\server/share",
			"a.png:stream",
			"D:x.png",
		] {
			assert!(path(refused).is_err(), "{refused}");
		}
	}
}
