//! Turning file bytes into editor text and back, without losing anything.
//!
//! The editor always holds text with `\n` line endings. The original encoding,
//! BOM, line ending style and final newline are recorded in [`TextFormat`] and
//! restored on save. Only UTF-8 (with or without BOM) is editable: any other
//! encoding opens read-only, and binary files do not open as text at all.
use serde::{Deserialize, Serialize};

/// How many leading bytes are inspected to tell binary from text.
const SNIFF_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineEnding {
	Lf,
	CrLf,
	Cr,
}

impl LineEnding {
	pub fn as_str(self) -> &'static str {
		match self {
			LineEnding::Lf => "\n",
			LineEnding::CrLf => "\r\n",
			LineEnding::Cr => "\r",
		}
	}

	pub fn label(self) -> &'static str {
		match self {
			LineEnding::Lf => "LF",
			LineEnding::CrLf => "CRLF",
			LineEnding::Cr => "CR",
		}
	}

	/// The default for new files on this OS.
	pub fn native() -> Self {
		if cfg!(windows) {
			LineEnding::CrLf
		} else {
			LineEnding::Lf
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
	Utf8,
	/// UTF-8 with a byte order mark.
	Utf8Bom,
	Utf16Le,
	Utf16Be,
	/// Anything else, decoded lossily for display only.
	Unknown,
}

impl Encoding {
	pub fn label(&self) -> &'static str {
		match self {
			Encoding::Utf8 => "UTF-8",
			Encoding::Utf8Bom => "UTF-8 with BOM",
			Encoding::Utf16Le => "UTF-16 LE",
			Encoding::Utf16Be => "UTF-16 BE",
			Encoding::Unknown => "Unknown (not UTF-8)",
		}
	}

	pub fn is_writable(&self) -> bool {
		matches!(self, Encoding::Utf8 | Encoding::Utf8Bom)
	}
}

/// Everything about a file's bytes that the editor text does not hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextFormat {
	pub encoding: Encoding,
	pub line_ending: LineEnding,
	/// The file used more than one line ending style. On save every line gets
	/// `line_ending`, the style used most.
	pub mixed_line_endings: bool,
}

impl Default for TextFormat {
	fn default() -> Self {
		Self {
			encoding: Encoding::Utf8,
			line_ending: LineEnding::native(),
			mixed_line_endings: false,
		}
	}
}

/// The result of reading a file as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decoded {
	Text {
		/// Text with `\n` line endings.
		text: String,
		format: TextFormat,
		/// Why the file cannot be edited, if it cannot.
		read_only: Option<String>,
	},
	/// The file looks binary and is not opened as text.
	Binary,
}

/// Whether `bytes` look like a binary file.
pub fn looks_binary(bytes: &[u8]) -> bool {
	if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
		// UTF-16 text has NUL bytes by design.
		return false;
	}
	let head = &bytes[..bytes.len().min(SNIFF_BYTES)];
	if head.contains(&0) {
		return true;
	}
	// Many control characters other than whitespace also mean binary.
	let controls = head
		.iter()
		.filter(|&&b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0C | 0x1B))
		.count();
	!head.is_empty() && controls * 10 > head.len()
}

/// Splits `text` on any line ending, normalizing to `\n`, and reports the
/// dominant style.
fn normalize_line_endings(text: &str) -> (String, LineEnding, bool) {
	let mut out = String::with_capacity(text.len());
	let (mut lf, mut crlf, mut cr) = (0usize, 0usize, 0usize);
	let mut chars = text.chars().peekable();
	while let Some(c) = chars.next() {
		match c {
			'\r' => {
				if chars.peek() == Some(&'\n') {
					chars.next();
					crlf += 1;
				} else {
					cr += 1;
				}
				out.push('\n');
			}
			'\n' => {
				lf += 1;
				out.push('\n');
			}
			c => out.push(c),
		}
	}
	let kinds = [lf, crlf, cr].iter().filter(|&&n| n > 0).count();
	let ending = if lf == 0 && crlf == 0 && cr == 0 {
		LineEnding::native()
	} else if crlf >= lf && crlf >= cr {
		LineEnding::CrLf
	} else if lf >= cr {
		LineEnding::Lf
	} else {
		LineEnding::Cr
	};
	(out, ending, kinds > 1)
}

/// Decodes file bytes for the editor.
pub fn decode(bytes: &[u8]) -> Decoded {
	if looks_binary(bytes) {
		return Decoded::Binary;
	}
	let (encoding, text, read_only) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
		match std::str::from_utf8(rest) {
			Ok(text) => (Encoding::Utf8Bom, text.to_string(), None),
			Err(_) => lossy(rest),
		}
	} else if bytes.starts_with(&[0xFF, 0xFE]) {
		let (text, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(bytes);
		(
			Encoding::Utf16Le,
			text.into_owned(),
			Some("This file is UTF-16. Rubric only saves UTF-8, so it is open read-only.".into()),
		)
	} else if bytes.starts_with(&[0xFE, 0xFF]) {
		let (text, _) = encoding_rs::UTF_16BE.decode_with_bom_removal(bytes);
		(
			Encoding::Utf16Be,
			text.into_owned(),
			Some("This file is UTF-16. Rubric only saves UTF-8, so it is open read-only.".into()),
		)
	} else {
		match std::str::from_utf8(bytes) {
			Ok(text) => (Encoding::Utf8, text.to_string(), None),
			Err(_) => lossy(bytes),
		}
	};
	let (text, line_ending, mixed) = normalize_line_endings(&text);
	Decoded::Text {
		text,
		format: TextFormat {
			encoding,
			line_ending,
			mixed_line_endings: mixed,
		},
		read_only,
	}
}

fn lossy(bytes: &[u8]) -> (Encoding, String, Option<String>) {
	(
		Encoding::Unknown,
		String::from_utf8_lossy(bytes).into_owned(),
		Some(
			"This file is not valid UTF-8. It is shown read-only so that saving cannot damage it."
				.into(),
		),
	)
}

/// Encodes editor text (with `\n` line endings) back to file bytes.
pub fn encode(text: &str, format: &TextFormat) -> anyhow::Result<Vec<u8>> {
	if !format.encoding.is_writable() {
		anyhow::bail!("{} files are read-only in Rubric", format.encoding.label());
	}
	let mut out = Vec::with_capacity(text.len() + 3);
	if format.encoding == Encoding::Utf8Bom {
		out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
	}
	match format.line_ending {
		LineEnding::Lf => out.extend_from_slice(text.as_bytes()),
		ending => {
			for (i, line) in text.split('\n').enumerate() {
				if i > 0 {
					out.extend_from_slice(ending.as_str().as_bytes());
				}
				out.extend_from_slice(line.as_bytes());
			}
		}
	}
	Ok(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn text_of(bytes: &[u8]) -> (String, TextFormat, Option<String>) {
		match decode(bytes) {
			Decoded::Text {
				text,
				format,
				read_only,
			} => (text, format, read_only),
			Decoded::Binary => panic!("decoded as binary"),
		}
	}

	#[test]
	fn utf8_round_trip_keeps_final_newline_state() {
		for input in ["a\nb\n", "a\nb", "", "\n", "ğüşıöç\nĞÜŞİÖÇ"] {
			let (text, format, read_only) = text_of(input.as_bytes());
			assert!(read_only.is_none());
			let mut format = format;
			format.line_ending = LineEnding::Lf;
			assert_eq!(encode(&text, &format).unwrap(), input.as_bytes());
		}
	}

	#[test]
	fn crlf_and_bom_are_restored() {
		let input = b"\xEF\xBB\xBFfirst\r\nsecond\r\n";
		let (text, format, _) = text_of(input);
		assert_eq!(text, "first\nsecond\n");
		assert_eq!(format.encoding, Encoding::Utf8Bom);
		assert_eq!(format.line_ending, LineEnding::CrLf);
		assert!(!format.mixed_line_endings);
		assert_eq!(encode(&text, &format).unwrap(), input);
	}

	#[test]
	fn mixed_line_endings_are_reported_and_unified() {
		let (text, format, _) = text_of(b"a\r\nb\r\nc\nd");
		assert_eq!(text, "a\nb\nc\nd");
		assert!(format.mixed_line_endings);
		assert_eq!(format.line_ending, LineEnding::CrLf);
		assert_eq!(encode(&text, &format).unwrap(), b"a\r\nb\r\nc\r\nd");
	}

	#[test]
	fn old_mac_line_endings() {
		let (text, format, _) = text_of(b"a\rb\r");
		assert_eq!(text, "a\nb\n");
		assert_eq!(format.line_ending, LineEnding::Cr);
		assert_eq!(encode(&text, &format).unwrap(), b"a\rb\r");
	}

	#[test]
	fn invalid_utf8_opens_read_only_and_refuses_to_save() {
		let (text, format, read_only) = text_of(b"caf\xE9 latin-1");
		assert!(text.starts_with("caf"));
		assert_eq!(format.encoding, Encoding::Unknown);
		assert!(read_only.is_some());
		assert!(encode(&text, &format).is_err());
	}

	#[test]
	fn utf16_is_decoded_read_only() {
		let mut bytes = vec![0xFF, 0xFE];
		for unit in "şeker\r\n".encode_utf16() {
			bytes.extend_from_slice(&unit.to_le_bytes());
		}
		let (text, format, read_only) = text_of(&bytes);
		assert_eq!(text, "şeker\n");
		assert_eq!(format.encoding, Encoding::Utf16Le);
		assert!(read_only.is_some());
	}

	#[test]
	fn binary_files_are_detected() {
		assert_eq!(decode(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Decoded::Binary);
		assert_eq!(decode(&[1, 2, 3, 4, 5, 6, 7, 8, 1, 2]), Decoded::Binary);
		assert!(!looks_binary(b"plain\ttext\n"));
		assert!(!looks_binary(b"\x1b[31mansi colors\x1b[0m\n"));
	}
}
