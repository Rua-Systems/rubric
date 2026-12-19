//! The part of a file sent with a request, and cleaning up the answer.

/// At most `max_before` characters before `offset` and `max_after` after
/// it. A cut window starts and ends at line boundaries when the window
/// holds a line break, so no half line is sent.
pub fn window(text: &str, offset: usize, max_before: usize, max_after: usize) -> (&str, &str) {
	let offset = text.floor_char_boundary(offset.min(text.len()));
	let before = &text[..offset];
	let mut start = before
		.char_indices()
		.rev()
		.nth(max_before.saturating_sub(1))
		.map(|(index, _)| index)
		.unwrap_or(0);
	if max_before == 0 {
		start = offset;
	} else if start > 0
		&& !text[..start].ends_with('\n')
		&& let Some(newline) = text[start..offset].find('\n')
	{
		start += newline + 1;
	}
	let after = &text[offset..];
	let mut end = after
		.char_indices()
		.nth(max_after)
		.map(|(index, _)| offset + index)
		.unwrap_or(text.len());
	if end < text.len()
		&& let Some(newline) = text[offset..end].rfind('\n')
	{
		end = offset + newline + 1;
	}
	(&text[start..offset], &text[offset..end])
}

/// Longest suggestion shown, in lines.
pub const MAX_LINES: usize = 16;

/// The suggestion to show for a raw answer, or `None` if there is nothing
/// worth showing.
pub fn clean(raw: &str, suffix: &str) -> Option<String> {
	let mut text = raw.replace("\r\n", "\n");
	if let Some((index, _)) = text.match_indices('\n').nth(MAX_LINES - 1) {
		text.truncate(index);
	}
	// Models often repeat what already follows the cursor on this line.
	let rest_of_line = suffix.split('\n').next().unwrap_or_default().trim_end();
	if !rest_of_line.trim().is_empty() {
		let trimmed = text.trim_end();
		if let Some(kept) = trimmed.strip_suffix(rest_of_line) {
			text = kept.to_string();
		}
	}
	let text = text.trim_end().to_string();
	if text.trim().is_empty() || suffix.starts_with(&text) {
		return None;
	}
	Some(text)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn small_files_go_whole() {
		let text = "fn main() {\n\tlet ş = 1;\n}\n";
		let offset = text.find("1;").unwrap();
		assert_eq!(
			window(text, offset, 1000, 1000),
			(&text[..offset], &text[offset..])
		);
	}

	#[test]
	fn large_files_are_cut_at_line_boundaries() {
		let text = "line one\nline two\nline three ğ\nline four\nline five\n";
		let offset = text.find("three").unwrap();
		let (before, after) = window(text, offset, 12, 14);
		assert_eq!(before, "line ");
		assert_eq!(after, "three ğ\n");
		// A window that starts at a line start keeps that line.
		let (before, _) = window(text, offset, 14, 14);
		assert_eq!(before, "line two\nline ");
	}

	#[test]
	fn a_window_without_line_breaks_is_cut_at_characters() {
		let text = "çççççççççç";
		let offset = text.char_indices().nth(5).unwrap().0;
		let (before, after) = window(text, offset, 2, 3);
		assert_eq!(before, "çç");
		assert_eq!(after, "ççç");
		assert_eq!(window(text, offset, 0, 0), ("", ""));
	}

	#[test]
	fn answers_are_cleaned() {
		assert_eq!(clean("x + 1;\n", ""), Some("x + 1;".into()));
		assert_eq!(clean("  \n", ""), None);
		assert_eq!(clean("value);", ");\nnext"), Some("value".into()));
		assert_eq!(clean(");", ");"), None);
		assert_eq!(clean("a\r\nb", ""), Some("a\nb".into()));
		let long = "x\n".repeat(40);
		assert_eq!(clean(&long, "").unwrap().lines().count(), MAX_LINES);
	}
}
