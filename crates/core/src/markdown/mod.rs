//! What the Markdown preview needs besides drawing text: the outline, link
//! targets, formulas, diagrams and images. No UI.
pub mod drawing;
pub mod image;
mod link;
mod outline;

pub use link::{Link, resolve_link, resolve_path};
pub use outline::{Heading, anchor_offset, headings};

use ::markdown::{ParseOptions, mdast::Node};

/// The syntax the preview understands: GitHub flavored Markdown,
/// frontmatter and math. The app's text view must use the same.
fn options() -> ParseOptions {
	let mut options = ParseOptions::gfm();
	options.constructs.frontmatter = true;
	options.constructs.math_text = true;
	options.constructs.math_flow = true;
	options
}

/// Parses a document. `None` when the parser fails: `markdown` 1.0.0 panics
/// on some inputs, which must not take the editor down.
fn parse(text: &str) -> Option<Node> {
	std::panic::catch_unwind(|| ::markdown::to_mdast(text, &options()))
		.ok()?
		.ok()
}

/// Visits every node, parents first.
fn walk<'a>(node: &'a Node, visit: &mut impl FnMut(&'a Node)) {
	visit(node);
	for child in node.children().into_iter().flatten() {
		walk(child, visit);
	}
}

/// The formula of `$...$`, unless the dollar signs are amounts of money. The
/// rule of GitHub and pandoc: no space inside the signs, and no digit after
/// the closing one ("$5 and $10"). `` $`x`$ `` is GitHub's other spelling,
/// and `$$x$$` within a line is a large formula.
fn inline_math(value: &str, raw: &str, after: Option<char>) -> Option<drawing::Source> {
	let inside = raw.trim_matches('$');
	if inside.trim().is_empty() {
		return None;
	}
	if raw.starts_with("$$") {
		return Some(drawing::Source {
			kind: drawing::Kind::BlockMath,
			text: value.trim().to_string(),
		});
	}
	if inside.starts_with(char::is_whitespace)
		|| inside.ends_with(char::is_whitespace)
		|| after.is_some_and(|c| c.is_ascii_digit())
	{
		return None;
	}
	let tex = value
		.strip_prefix('`')
		.and_then(|rest| rest.strip_suffix('`'))
		.unwrap_or(value);
	Some(drawing::Source {
		kind: drawing::Kind::InlineMath,
		text: tex.to_string(),
	})
}

/// What to draw for a node of the document `source`, if it is a formula or a
/// diagram.
pub fn drawing_of(node: &Node, source: &str) -> Option<drawing::Source> {
	let (kind, text) = match node {
		Node::Math(math) => (drawing::Kind::BlockMath, math.value.clone()),
		Node::InlineMath(math) => {
			let position = math.position.as_ref()?;
			let raw = source.get(position.start.offset..position.end.offset)?;
			let after = source.get(position.end.offset..)?.chars().next();
			return inline_math(&math.value, raw, after);
		}
		Node::Code(code) => match code.lang.as_deref()?.to_ascii_lowercase().as_str() {
			"mermaid" => (drawing::Kind::Diagram, code.value.clone()),
			"math" => (drawing::Kind::BlockMath, code.value.clone()),
			_ => return None,
		},
		_ => return None,
	};
	Some(drawing::Source { kind, text })
}

/// The formulas and diagrams of a document, each once. `None` when the
/// document cannot be parsed; the text view must not get it then, because its
/// parser is the same one and would fail where nothing catches it.
pub fn drawings(text: &str) -> Option<Vec<drawing::Source>> {
	let root = parse(text)?;
	let mut found = Vec::new();
	walk(&root, &mut |node| {
		if let Some(source) = drawing_of(node, text)
			&& !found.contains(&source)
		{
			found.push(source);
		}
	});
	Some(found)
}

#[cfg(test)]
mod tests {
	use super::drawing::Kind;
	use super::*;

	fn found(text: &str) -> Vec<(Kind, String)> {
		drawings(text)
			.expect("the text parses")
			.into_iter()
			.map(|source| (source.kind, source.text))
			.collect()
	}

	#[test]
	fn finds_formulas_and_diagrams_once() {
		let text = "$a^2$ and $a^2$\n\n$$\nb\n$$\n\n> ```mermaid\n> graph TD\n> ```\n\n```rust\nlet x = \"$c$\";\n```\n\n```math\nd\n```\n\n$`e`$\n";
		assert_eq!(
			found(text),
			[
				(Kind::InlineMath, "a^2".to_string()),
				(Kind::BlockMath, "b".to_string()),
				(Kind::Diagram, "graph TD".to_string()),
				(Kind::BlockMath, "d".to_string()),
				(Kind::InlineMath, "e".to_string()),
			]
		);
	}

	#[test]
	fn money_is_not_math() {
		assert!(found("It costs $5 and $10 today.").is_empty());
		assert!(found("From $ 5 to 6 $ more").is_empty());
		assert_eq!(found("Energy: $E=mc^2$.").len(), 1);
		assert_eq!(
			found("Large: $$ a+b $$ here"),
			[(Kind::BlockMath, "a+b".to_string())]
		);
	}
}
