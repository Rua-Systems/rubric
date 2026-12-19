//! Text search: the query type shared by local and remote search, and the
//! local implementation.
use std::path::Path;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// Longest line kept in a search result; longer lines are cut.
const MAX_LINE_CHARS: usize = 400;
/// Files larger than this are skipped by project search.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
	pub pattern: String,
	pub regex: bool,
	pub case_sensitive: bool,
	pub whole_word: bool,
	pub max_results: usize,
}

impl SearchQuery {
	pub fn literal(pattern: impl Into<String>) -> Self {
		Self {
			pattern: pattern.into(),
			regex: false,
			case_sensitive: false,
			whole_word: false,
			max_results: 2000,
		}
	}

	/// The query as a regular expression (also used for in-file find).
	pub fn to_regex(&self) -> anyhow::Result<Regex> {
		let mut source = if self.regex {
			self.pattern.clone()
		} else {
			regex::escape(&self.pattern)
		};
		if self.whole_word {
			source = format!(r"\b(?:{source})\b");
		}
		RegexBuilder::new(&source)
			.case_insensitive(!self.case_sensitive)
			.multi_line(true)
			.build()
			.map_err(|error| anyhow::anyhow!("invalid regular expression: {error}"))
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatch {
	/// Path relative to the search root, with forward slashes.
	pub path: String,
	/// Zero-based line number.
	pub line: u32,
	/// The line's text (cut if very long).
	pub line_text: String,
	/// Byte range of the match inside `line_text`.
	pub start: usize,
	pub end: usize,
	/// Byte offset of the match in the full line (differs from `start` when
	/// the line was cut).
	pub column: usize,
}

/// Searches `root` on the local disk, respecting `.gitignore`, `.ignore` and
/// hidden `.git` folders. Blocking: call it from a blocking task.
pub fn search_local(root: &Path, query: &SearchQuery) -> anyhow::Result<Vec<SearchMatch>> {
	let regex = query.to_regex()?;
	let mut results = Vec::new();
	for entry in walker(root).build() {
		let Ok(entry) = entry else { continue };
		if !entry.file_type().is_some_and(|t| t.is_file()) {
			continue;
		}
		if entry.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
			continue;
		}
		let Ok(bytes) = std::fs::read(entry.path()) else {
			continue;
		};
		if crate::text::looks_binary(&bytes) {
			continue;
		}
		let text = String::from_utf8_lossy(&bytes);
		let relative = relative_slash_path(root, entry.path());
		search_text(&relative, &text, &regex, query.max_results, &mut results);
		if results.len() >= query.max_results {
			break;
		}
	}
	Ok(results)
}

/// Appends the matches of `regex` in `text` to `results`.
pub fn search_text(
	path: &str,
	text: &str,
	regex: &Regex,
	max_results: usize,
	results: &mut Vec<SearchMatch>,
) {
	for (number, line) in text.lines().enumerate() {
		if !search_line(path, number as u32, line, regex, max_results, results) {
			return;
		}
	}
}

/// Appends the matches of `regex` in one line. Returns false once
/// `max_results` is reached.
pub fn search_line(
	path: &str,
	number: u32,
	line: &str,
	regex: &Regex,
	max_results: usize,
	results: &mut Vec<SearchMatch>,
) -> bool {
	for found in regex.find_iter(line) {
		if found.start() == found.end() {
			continue;
		}
		if results.len() >= max_results {
			return false;
		}
		let (line_text, start, end) = clip_line(line, found.start(), found.end());
		results.push(SearchMatch {
			path: path.to_string(),
			line: number,
			line_text,
			start,
			end,
			column: found.start(),
		});
	}
	results.len() < max_results
}

/// Cuts very long lines around the match, keeping byte offsets valid.
fn clip_line(line: &str, start: usize, end: usize) -> (String, usize, usize) {
	if line.chars().count() <= MAX_LINE_CHARS {
		return (line.to_string(), start, end);
	}
	let mut from = start.saturating_sub(MAX_LINE_CHARS / 2);
	while !line.is_char_boundary(from) {
		from -= 1;
	}
	let mut to = (from + MAX_LINE_CHARS * 2).min(line.len()).max(end);
	while !line.is_char_boundary(to) {
		to += 1;
	}
	(line[from..to].to_string(), start - from, end - from)
}

/// Files under `root`, relative, with forward slashes.
pub fn files_local(root: &Path, limit: usize) -> Vec<String> {
	let mut files = Vec::new();
	for entry in walker(root).build().flatten() {
		if entry.file_type().is_some_and(|t| t.is_file()) {
			files.push(relative_slash_path(root, entry.path()));
			if files.len() >= limit {
				break;
			}
		}
	}
	files
}

fn walker(root: &Path) -> ignore::WalkBuilder {
	let mut builder = ignore::WalkBuilder::new(root);
	builder
		.hidden(false)
		.git_ignore(true)
		.git_exclude(true)
		.git_global(true)
		.require_git(false)
		.filter_entry(|entry| entry.file_name() != ".git");
	builder
}

fn relative_slash_path(root: &Path, path: &Path) -> String {
	let relative = path.strip_prefix(root).unwrap_or(path);
	relative
		.components()
		.map(|c| c.as_os_str().to_string_lossy())
		.collect::<Vec<_>>()
		.join("/")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn write(root: &Path, rel: &str, content: &str) {
		let path = root.join(rel);
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		std::fs::write(path, content).unwrap();
	}

	#[test]
	fn respects_gitignore_and_skips_binary() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		write(root, ".gitignore", "dist/\n*.log\n");
		write(root, "src/main.ts", "const şehir = 1;\nlet x = şehir;\n");
		write(root, "dist/out.js", "const şehir = 2;\n");
		write(root, "debug.log", "şehir\n");
		std::fs::write(root.join("image.bin"), "\0\0\0şehir").unwrap();
		write(root, ".git/config", "şehir");

		// Case-insensitive with Turkish letters: Ş folds to ş, and ASCII I to i.
		let results = search_local(root, &SearchQuery::literal("ŞEHIR")).unwrap();
		let paths: Vec<_> = results.iter().map(|m| m.path.as_str()).collect();
		assert_eq!(paths, vec!["src/main.ts", "src/main.ts"]);
		assert_eq!(results[1].line, 1);
		assert_eq!(
			&results[1].line_text[results[1].start..results[1].end],
			"şehir"
		);

		let files = files_local(root, 100);
		assert!(files.contains(&"src/main.ts".to_string()));
		assert!(
			!files
				.iter()
				.any(|f| f.starts_with("dist/") || f.ends_with(".log"))
		);
		assert!(!files.iter().any(|f| f.starts_with(".git/")));
	}

	#[test]
	fn case_whole_word_and_regex() {
		let regex = |q: SearchQuery| q.to_regex().unwrap();
		let mut q = SearchQuery::literal("Foo");
		assert!(regex(q.clone()).is_match("a foo b"));
		q.case_sensitive = true;
		assert!(!regex(q.clone()).is_match("a foo b"));
		q.whole_word = true;
		assert!(!regex(q.clone()).is_match("Foobar"));
		assert!(regex(q.clone()).is_match("x Foo."));
		let mut r = SearchQuery::literal(r"fn \w+\(");
		r.regex = true;
		assert!(regex(r.clone()).is_match("pub fn main()"));
		r.pattern = "(".into();
		assert!(r.to_regex().is_err());
		let mut lit = SearchQuery::literal("a.b");
		lit.case_sensitive = true;
		assert!(!regex(lit).is_match("axb"));
	}

	#[test]
	fn long_lines_are_clipped_around_the_match() {
		let line = format!("{}needle{}", "ğ".repeat(1000), "x".repeat(1000));
		let regex = SearchQuery::literal("needle").to_regex().unwrap();
		let mut results = Vec::new();
		search_text("f", &line, &regex, 10, &mut results);
		let m = &results[0];
		assert!(m.line_text.len() < line.len());
		assert_eq!(&m.line_text[m.start..m.end], "needle");
	}
}
