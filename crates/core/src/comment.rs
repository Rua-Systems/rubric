//! Comment toggling on whole lines.
use std::ops::Range;

use crate::language::Language;

/// The byte range of lines `first..=last` (without the newline after the last
/// one).
pub fn line_span(text: &str, first: usize, last: usize) -> Range<usize> {
	let mut start = None;
	let mut offset = 0;
	for (index, line) in text.split('\n').enumerate() {
		if index == first {
			start = Some(offset);
		}
		if index == last {
			return start.unwrap_or(offset)..offset + line.len();
		}
		offset += line.len() + 1;
	}
	let start = start.unwrap_or(text.len());
	start..text.len()
}

/// Toggles comments on lines `first..=last`. Returns the byte range of those
/// lines and the text that replaces it, or `None` when the language has no
/// comment syntax.
///
/// With a line comment token, the lines are commented at their smallest
/// indentation, or uncommented when every non-blank line already is. Without
/// one, the whole span is wrapped in (or unwrapped from) a block comment.
pub fn toggle(
	text: &str,
	first: usize,
	last: usize,
	language: &Language,
) -> Option<(Range<usize>, String)> {
	let span = line_span(text, first, last.max(first));
	let lines: Vec<&str> = text[span.clone()].split('\n').collect();
	if let Some(token) = language.line_comment {
		return Some((span, toggle_line_comments(&lines, token)));
	}
	let (open, close) = language.block_comment?;
	Some((span.clone(), toggle_block(&text[span], open, close)))
}

fn indent_of(line: &str) -> usize {
	line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn toggle_line_comments(lines: &[&str], token: &str) -> String {
	let content: Vec<&&str> = lines
		.iter()
		.filter(|line| !line.trim().is_empty())
		.collect();
	if content.is_empty() {
		return lines.join("\n");
	}
	let all_commented = content
		.iter()
		.all(|line| line[indent_of(line)..].starts_with(token));
	let out: Vec<String> = if all_commented {
		lines
			.iter()
			.map(|line| {
				let indent = indent_of(line);
				let rest = &line[indent..];
				match rest.strip_prefix(token) {
					Some(after) => {
						let after = after.strip_prefix(' ').unwrap_or(after);
						format!("{}{after}", &line[..indent])
					}
					None => line.to_string(),
				}
			})
			.collect()
	} else {
		let column = content
			.iter()
			.map(|line| indent_of(line))
			.min()
			.unwrap_or(0);
		lines
			.iter()
			.map(|line| {
				if line.trim().is_empty() {
					line.to_string()
				} else {
					format!("{}{token} {}", &line[..column], &line[column..])
				}
			})
			.collect()
	};
	out.join("\n")
}

fn toggle_block(span: &str, open: &str, close: &str) -> String {
	let start = indent_of(span);
	let trimmed_end = span.trim_end_matches([' ', '\t', '\n']).len();
	if start >= trimmed_end {
		return span.to_string();
	}
	let inner = &span[start..trimmed_end];
	if let Some(body) = inner
		.strip_prefix(open)
		.and_then(|body| body.strip_suffix(close))
	{
		let body = body.strip_prefix(' ').unwrap_or(body);
		let body = body.strip_suffix(' ').unwrap_or(body);
		return format!("{}{body}{}", &span[..start], &span[trimmed_end..]);
	}
	format!(
		"{}{open} {inner} {close}{}",
		&span[..start],
		&span[trimmed_end..]
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::language::by_id;

	fn apply(text: &str, first: usize, last: usize, language: &str) -> String {
		let (range, replacement) = toggle(text, first, last, &by_id(language).unwrap()).unwrap();
		let mut out = text.to_string();
		out.replace_range(range, &replacement);
		out
	}

	#[test]
	fn line_comments_toggle_at_the_smallest_indentation() {
		let text = "fn a() {\n\tlet x = 1;\n\n\t\tlet y = 2;\n}\n";
		let commented = apply(text, 1, 3, "rust");
		assert_eq!(
			commented,
			"fn a() {\n\t// let x = 1;\n\n\t// \tlet y = 2;\n}\n"
		);
		assert_eq!(apply(&commented, 1, 3, "rust"), text);
	}

	#[test]
	fn mixed_lines_get_commented() {
		let text = "# a\nb\n";
		assert_eq!(apply(text, 0, 1, "python"), "# # a\n# b\n");
		assert_eq!(apply("# a\n#b\n", 0, 1, "python"), "a\nb\n");
	}

	#[test]
	fn block_comments_wrap_the_span() {
		let text = "<div>\n  <p>ş</p>\n</div>";
		let commented = apply(text, 1, 1, "html");
		assert_eq!(commented, "<div>\n  <!-- <p>ş</p> -->\n</div>");
		assert_eq!(apply(&commented, 1, 1, "html"), text);
		assert_eq!(apply("a { }\n", 0, 0, "css"), "/* a { } */\n");
	}

	#[test]
	fn languages_without_comments_do_nothing() {
		assert!(toggle("{}", 0, 0, &by_id("json").unwrap()).is_none());
	}

	#[test]
	fn spans_cover_whole_lines() {
		assert_eq!(line_span("ab\ncd\nef", 1, 1), 3..5);
		assert_eq!(line_span("ab\ncd\nef", 0, 2), 0..8);
		assert_eq!(line_span("ab\n", 1, 1), 3..3);
	}
}
