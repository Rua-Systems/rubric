//! Positions in a text: byte offsets on our side, LSP line and character
//! positions on the server's side. Servers count characters in UTF-16 code
//! units unless they agreed to another encoding.
use lsp_types::Position;

/// How a server counts characters in a line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
	Utf8,
	#[default]
	Utf16,
	Utf32,
}

impl Encoding {
	pub fn from_lsp(kind: Option<&lsp_types::PositionEncodingKind>) -> Self {
		match kind.map(|kind| kind.as_str()) {
			Some("utf-8") => Self::Utf8,
			Some("utf-32") => Self::Utf32,
			_ => Self::Utf16,
		}
	}

	fn width(self, c: char) -> usize {
		match self {
			Self::Utf8 => c.len_utf8(),
			Self::Utf16 => c.len_utf16(),
			Self::Utf32 => 1,
		}
	}
}

/// The start of every line of a text, for quick conversions.
pub struct LineIndex<'a> {
	text: &'a str,
	starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
	pub fn new(text: &'a str) -> Self {
		let mut starts = vec![0];
		starts.extend(text.match_indices('\n').map(|(index, _)| index + 1));
		Self { text, starts }
	}

	/// The line's text without its line break.
	fn line(&self, line: usize) -> &'a str {
		let start = self.starts[line];
		let end = self
			.starts
			.get(line + 1)
			.map(|next| next - 1)
			.unwrap_or(self.text.len());
		let text = &self.text[start..end];
		text.strip_suffix('\r').unwrap_or(text)
	}

	pub fn position(&self, offset: usize, encoding: Encoding) -> Position {
		let offset = self.text.floor_char_boundary(offset.min(self.text.len()));
		let line = self.starts.partition_point(|start| *start <= offset) - 1;
		let start = self.starts[line];
		let character: usize = self.text[start..offset]
			.chars()
			.map(|c| encoding.width(c))
			.sum();
		Position::new(line as u32, character as u32)
	}

	/// The byte offset of a position. Positions past the end of a line or
	/// of the text are clamped, as the protocol asks.
	pub fn offset(&self, position: Position, encoding: Encoding) -> usize {
		let line = position.line as usize;
		if line >= self.starts.len() {
			return self.text.len();
		}
		let text = self.line(line);
		let mut units = 0;
		for (index, c) in text.char_indices() {
			if units >= position.character as usize {
				return self.starts[line] + index;
			}
			units += encoding.width(c);
		}
		self.starts[line] + text.len()
	}

	/// The position counted in characters (Unicode scalar values), as the
	/// editor component counts them.
	pub fn to_chars(&self, position: Position, encoding: Encoding) -> Position {
		self.position(self.offset(position, encoding), Encoding::Utf32)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn utf16_surrogates_and_turkish_letters() {
		let text = "ağaç\r\n😀x = 1\nson";
		let index = LineIndex::new(text);
		let x = text.find('x').unwrap();
		assert_eq!(index.position(x, Encoding::Utf16), Position::new(1, 2));
		assert_eq!(index.position(x, Encoding::Utf32), Position::new(1, 1));
		assert_eq!(index.position(x, Encoding::Utf8), Position::new(1, 4));
		assert_eq!(index.offset(Position::new(1, 2), Encoding::Utf16), x);
		assert_eq!(
			index.offset(Position::new(0, 3), Encoding::Utf16),
			"ağa".len()
		);
		// Past the end of a line stops before the line break.
		assert_eq!(
			index.offset(Position::new(0, 99), Encoding::Utf16),
			"ağaç".len()
		);
		assert_eq!(
			index.offset(Position::new(9, 0), Encoding::Utf16),
			text.len()
		);
		assert_eq!(
			index.to_chars(Position::new(1, 2), Encoding::Utf16),
			Position::new(1, 1)
		);
	}
}
