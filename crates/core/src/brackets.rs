//! Bracket matching around the cursor.
//!
//! The scan counts brackets of the same kind and does not know about
//! strings or comments, so a bracket inside a string can pair with one in
//! code. It stops after [`SCAN_LIMIT`] bytes.

/// How far the scan looks for the partner, in bytes.
pub const SCAN_LIMIT: usize = 200_000;

const PAIRS: [(u8, u8); 3] = [(b'(', b')'), (b'[', b']'), (b'{', b'}')];

/// The byte offsets of a bracket next to `cursor` and its partner. The
/// bracket after the cursor is tried first, then the one before it.
pub fn find_pair(text: &str, cursor: usize) -> Option<(usize, usize)> {
	let bytes = text.as_bytes();
	let candidates = [Some(cursor), cursor.checked_sub(1)];
	for at in candidates.into_iter().flatten() {
		if at >= bytes.len() {
			continue;
		}
		if let Some(partner) = partner_of(bytes, at) {
			return Some((at, partner));
		}
	}
	None
}

fn partner_of(bytes: &[u8], at: usize) -> Option<usize> {
	let byte = bytes[at];
	for (open, close) in PAIRS {
		if byte == open {
			let mut depth = 0usize;
			let end = (at + SCAN_LIMIT).min(bytes.len());
			for (index, &b) in bytes.iter().enumerate().take(end).skip(at) {
				if b == open {
					depth += 1;
				} else if b == close {
					depth -= 1;
					if depth == 0 {
						return Some(index);
					}
				}
			}
			return None;
		}
		if byte == close {
			let mut depth = 0usize;
			let start = at.saturating_sub(SCAN_LIMIT);
			for index in (start..=at).rev() {
				let b = bytes[index];
				if b == close {
					depth += 1;
				} else if b == open {
					depth -= 1;
					if depth == 0 {
						return Some(index);
					}
				}
			}
			return None;
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn pairs_after_and_before_the_cursor() {
		let text = "fn a(b: [u8; 2]) { ş }";
		// Cursor before '('.
		assert_eq!(find_pair(text, 4), Some((4, 15)));
		// Cursor after ')'.
		assert_eq!(find_pair(text, 16), Some((15, 4)));
		// Cursor before '{', across a two-byte character.
		let open = text.find('{').unwrap();
		assert_eq!(find_pair(text, open), Some((open, text.len() - 1)));
		assert_eq!(find_pair(text, 1), None);
	}

	#[test]
	fn unbalanced_brackets_have_no_partner() {
		assert_eq!(find_pair("((a)", 0), None);
		assert_eq!(find_pair("a)", 2), None);
		assert_eq!(find_pair("", 0), None);
	}
}
