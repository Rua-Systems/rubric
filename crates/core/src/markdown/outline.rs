//! The headings of a document and the anchors links can point to.
use std::collections::HashMap;

use ::markdown::mdast::Node;

use super::{link::percent_decode, parse, walk};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
	/// 1 to 6.
	pub level: u8,
	/// The text without markup.
	pub text: String,
	/// The name links use, as on GitHub.
	pub slug: String,
	/// Byte offset of the heading in the document.
	pub offset: usize,
}

/// The headings, in order.
pub fn headings(text: &str) -> Vec<Heading> {
	let Some(root) = parse(text) else {
		return Vec::new();
	};
	let mut seen: HashMap<String, usize> = HashMap::new();
	let mut found = Vec::new();
	walk(&root, &mut |node| {
		if let Node::Heading(heading) = node {
			let mut title = String::new();
			walk(node, &mut |inner| match inner {
				Node::Text(text) => title.push_str(&text.value),
				Node::InlineCode(code) => title.push_str(&code.value),
				Node::InlineMath(math) => title.push_str(&math.value),
				_ => {}
			});
			let base = slug(&title);
			// Repeated headings get -1, -2 and so on.
			let slug = match seen.get_mut(&base) {
				Some(count) => {
					*count += 1;
					format!("{base}-{count}")
				}
				None => {
					seen.insert(base.clone(), 0);
					base
				}
			};
			found.push(Heading {
				level: heading.depth,
				text: title.trim().to_string(),
				slug,
				offset: heading
					.position
					.as_ref()
					.map_or(0, |position| position.start.offset),
			});
		}
	});
	found
}

/// GitHub's heading anchor: lowercase, spaces as dashes, punctuation gone.
fn slug(title: &str) -> String {
	title
		.trim()
		.to_lowercase()
		.chars()
		.filter_map(|c| match c {
			' ' => Some('-'),
			'-' | '_' => Some(c),
			// Combining marks belong to their letter ("i̇" from "İ").
			'\u{300}'..='\u{36f}' => Some(c),
			c if c.is_alphanumeric() => Some(c),
			_ => None,
		})
		.collect()
}

/// Where `#anchor` points: a heading, or an HTML element with that `id` or
/// `name`.
pub fn anchor_offset(text: &str, anchor: &str) -> Option<usize> {
	let anchor = percent_decode(anchor).to_lowercase();
	if let Some(heading) = headings(text).iter().find(|item| item.slug == anchor) {
		return Some(heading.offset);
	}
	let pattern = format!(
		r#"(?i)<[a-z][^<>]*\s(?:id|name)\s*=\s*["']?{}["'\s/>]"#,
		regex::escape(&anchor)
	);
	regex::Regex::new(&pattern)
		.ok()?
		.find(text)
		.map(|found| found.start())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn slugs_match_github() {
		let text = "# Hello, World!\n\n## `cargo build` & *friends*\n\n## Aynı\n\n## Aynı\n\nSetext Title\n---\n\n```\n# not a heading\n```\n";
		let found: Vec<(u8, String)> = headings(text)
			.into_iter()
			.map(|heading| (heading.level, heading.slug))
			.collect();
		assert_eq!(
			found,
			[
				(1, "hello-world".to_string()),
				(2, "cargo-build--friends".to_string()),
				(2, "aynı".to_string()),
				(2, "aynı-1".to_string()),
				(2, "setext-title".to_string()),
			]
		);
	}

	#[test]
	fn anchors_are_found() {
		let text = "# One\n\ntext\n\n## Şehir Adı\n\n<a id=\"custom\"></a>\n";
		assert_eq!(anchor_offset(text, "one"), Some(0));
		assert_eq!(
			anchor_offset(text, "%C5%9Fehir-ad%C4%B1"),
			text.find("## Şehir")
		);
		assert_eq!(anchor_offset(text, "custom"), text.find("<a id"));
		assert_eq!(anchor_offset(text, "missing"), None);
	}
}
