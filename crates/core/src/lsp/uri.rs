//! `file:` URIs for locations. A language server sees the paths of the
//! machine it runs on: local paths for local files, POSIX paths for files
//! on an SSH host (the server runs there too).
use std::str::FromStr as _;

use lsp_types::Uri;

use crate::location::{Host, Location, PathFlavor};

const KEEP: &[u8] = b"-._~/!$&'()*+,;=@";

pub fn to_uri(location: &Location) -> anyhow::Result<Uri> {
	let path = match location.flavor() {
		PathFlavor::Windows => {
			let path = location.path().replace('\\', "/");
			let path = upper_drive(&path);
			format!("/{path}")
		}
		PathFlavor::Posix => location.path().to_string(),
	};
	let mut text = String::from("file://");
	for byte in path.bytes() {
		if byte.is_ascii_alphanumeric() || KEEP.contains(&byte) {
			text.push(byte as char);
		} else if byte == b':' && text.len() == "file:///C".len() {
			// The colon of a drive letter.
			text.push(':');
		} else {
			text.push_str(&format!("%{byte:02X}"));
		}
	}
	Uri::from_str(&text)
		.map_err(|err| anyhow::anyhow!("cannot make a URI for {}: {err}", location.path()))
}

/// The location a `file:` URI from a server on `host` points to.
pub fn from_uri(uri: &Uri, host: &Host) -> Option<Location> {
	let text = uri.as_str();
	let rest = text.strip_prefix("file://")?;
	// An authority other than empty or localhost is a network share.
	let path = if let Some(path) = rest.strip_prefix("localhost") {
		path
	} else {
		rest
	};
	if !path.starts_with('/') {
		return None;
	}
	let path = percent_decode(path)?;
	let path = match host.flavor() {
		PathFlavor::Windows => {
			let trimmed = path.strip_prefix('/').unwrap_or(&path);
			upper_drive(trimmed).replace('/', "\\")
		}
		PathFlavor::Posix => path,
	};
	Some(Location::new(host.clone(), path))
}

/// Whether two locations name the same file. Windows paths compare without
/// case.
pub fn same_file(a: &Location, b: &Location) -> bool {
	if a.host() != b.host() {
		return false;
	}
	match a.flavor() {
		PathFlavor::Windows => {
			let normal = |path: &str| path.replace('/', "\\").to_lowercase();
			normal(a.path()) == normal(b.path())
		}
		PathFlavor::Posix => a.path() == b.path(),
	}
}

fn upper_drive(path: &str) -> String {
	let bytes = path.as_bytes();
	if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
		let mut out = path.to_string();
		out[..1].make_ascii_uppercase();
		out
	} else {
		path.to_string()
	}
}

fn percent_decode(text: &str) -> Option<String> {
	let bytes = text.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%' {
			let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
			out.push(u8::from_str_radix(hex, 16).ok()?);
			i += 3;
		} else {
			out.push(bytes[i]);
			i += 1;
		}
	}
	String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn remote_paths_keep_their_form() {
		let host = Host::Ssh("box".into());
		let location = Location::new(host.clone(), "/home/ş ğ/a#b.ts");
		let uri = to_uri(&location).unwrap();
		assert_eq!(uri.as_str(), "file:///home/%C5%9F%20%C4%9F/a%23b.ts");
		assert_eq!(from_uri(&uri, &host), Some(location));
	}

	#[test]
	fn windows_drive_letters() {
		if Host::Local.flavor() != PathFlavor::Windows {
			return;
		}
		let location = Location::new(Host::Local, r"c:\Users\a b\ç.ts");
		let uri = to_uri(&location).unwrap();
		assert_eq!(uri.as_str(), "file:///C:/Users/a%20b/%C3%A7.ts");
		// Servers often send the drive in lower case with an encoded colon.
		let from_server = Uri::from_str("file:///c%3A/Users/a%20b/%C3%A7.ts").unwrap();
		let back = from_uri(&from_server, &Host::Local).unwrap();
		assert_eq!(back.path(), r"C:\Users\a b\ç.ts");
		assert!(same_file(&back, &location));
		let mixed = Location::new(Host::Local, r"C:/Users\a b/ç.ts");
		assert!(same_file(&back, &mixed));
	}
}
