//! Language detection by file name, and the comment syntax of each language.

/// A language Rubric knows. `id` is the name the editor's highlighter and
/// language servers use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language {
	pub id: &'static str,
	/// Shown in the status bar.
	pub name: &'static str,
	pub line_comment: Option<&'static str>,
	pub block_comment: Option<(&'static str, &'static str)>,
}

const fn lang(
	id: &'static str,
	name: &'static str,
	line_comment: Option<&'static str>,
	block_comment: Option<(&'static str, &'static str)>,
) -> Language {
	Language {
		id,
		name,
		line_comment,
		block_comment,
	}
}

const C_BLOCK: Option<(&str, &str)> = Some(("/*", "*/"));
const HTML_BLOCK: Option<(&str, &str)> = Some(("<!--", "-->"));

pub const PLAIN: Language = lang("text", "Plain Text", None, None);

pub const LANGUAGES: &[Language] = &[
	lang("javascript", "JavaScript", Some("//"), C_BLOCK),
	lang("typescript", "TypeScript", Some("//"), C_BLOCK),
	lang("tsx", "TSX", Some("//"), C_BLOCK),
	lang("svelte", "Svelte", None, HTML_BLOCK),
	lang("html", "HTML", None, HTML_BLOCK),
	lang("css", "CSS", None, C_BLOCK),
	lang("json", "JSON", None, None),
	lang("markdown", "Markdown", None, HTML_BLOCK),
	lang("toml", "TOML", Some("#"), None),
	lang("yaml", "YAML", Some("#"), None),
	lang("sql", "SQL", Some("--"), C_BLOCK),
	lang("bash", "Shell", Some("#"), None),
	lang("c", "C", Some("//"), C_BLOCK),
	lang("cpp", "C++", Some("//"), C_BLOCK),
	lang("rust", "Rust", Some("//"), C_BLOCK),
	lang("python", "Python", Some("#"), None),
	PLAIN,
];

/// The language with this id, if Rubric knows it.
pub fn by_id(id: &str) -> Option<Language> {
	LANGUAGES.iter().copied().find(|language| language.id == id)
}

/// Detects the language from a file name (not a path). Unknown files are
/// plain text.
pub fn detect(file_name: &str) -> Language {
	let lower = file_name.to_lowercase();
	let id = match lower.as_str() {
		".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".bash_aliases" => "bash",
		"cargo.lock" | "pipfile" | "poetry.lock" => "toml",
		".prettierrc" | ".eslintrc" | ".babelrc" | "tsconfig.json" | "jsconfig.json" => "json",
		_ => {
			let extension = lower.rsplit_once('.');
			match extension {
				Some((stem, ext)) if !stem.is_empty() => by_extension(ext),
				_ => "text",
			}
		}
	};
	by_id(id).unwrap_or(PLAIN)
}

fn by_extension(extension: &str) -> &'static str {
	match extension {
		"js" | "mjs" | "cjs" | "jsx" => "javascript",
		"ts" | "mts" | "cts" => "typescript",
		"tsx" => "tsx",
		"svelte" => "svelte",
		// Angular templates have no grammar of their own; HTML covers them.
		"html" | "htm" | "xhtml" => "html",
		"css" | "scss" | "less" => "css",
		"json" | "jsonc" | "json5" | "webmanifest" => "json",
		"md" | "markdown" | "mdx" => "markdown",
		"toml" => "toml",
		"yml" | "yaml" => "yaml",
		"sql" => "sql",
		"sh" | "bash" | "zsh" | "ksh" => "bash",
		"c" | "h" => "c",
		"cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "h++" | "ipp" => "cpp",
		"rs" => "rust",
		"py" | "pyi" | "pyw" => "python",
		_ => "text",
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn detects_by_extension_and_name() {
		assert_eq!(detect("main.rs").id, "rust");
		assert_eq!(detect("App.TSX").id, "tsx");
		assert_eq!(detect("app.component.html").id, "html");
		assert_eq!(detect("+page.svelte").id, "svelte");
		assert_eq!(detect("Cargo.lock").id, "toml");
		assert_eq!(detect(".bashrc").id, "bash");
		assert_eq!(detect("notes").id, "text");
		assert_eq!(detect(".gitignore").id, "text");
		assert_eq!(detect("şablon.yaml").id, "yaml");
	}

	#[test]
	fn every_language_has_a_known_id() {
		for language in LANGUAGES {
			assert_eq!(by_id(language.id), Some(*language));
		}
	}
}
