//! Profiles: plain TOML files that give a folder the tools of its stack
//! (language servers, a formatter, snippets and named commands).
//!
//! The active file decides the profile: Rubric looks upward from the file's
//! folder to the opened folder, and the nearest folder that matches a
//! profile wins. In one folder, the most specific profile wins: project and
//! user profiles first, then Angular, SvelteKit, React and Node.js.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Deserialize;

use crate::config::LspServerConfig;
use crate::fs::FileSystem;
use crate::location::{Host, Location};

/// The folder of project profiles, inside the opened folder.
pub const PROJECT_DIR: &str = ".rubric";
/// The folder of user profiles, inside the config folder.
pub const USER_DIR: &str = "profiles";
/// The `profile_overrides` value that turns profiles off for a folder.
pub const NONE: &str = "none";

const BUILT_IN: &[(&str, &str)] = &[
	("angular", include_str!("../profiles/angular.toml")),
	("sveltekit", include_str!("../profiles/sveltekit.toml")),
	("react", include_str!("../profiles/react.toml")),
	("node", include_str!("../profiles/node.toml")),
];

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileFile {
	pub name: String,
	pub detect: Detect,
	pub lsp: BTreeMap<String, LspServerConfig>,
	pub formatter: Option<Formatter>,
	pub snippets: Vec<Snippet>,
	pub commands: Vec<NamedCommand>,
}

/// When a folder matches. Every rule that is given must hold.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Detect {
	/// Any of these files is in the folder.
	pub files: Vec<String>,
	/// `package.json` lists any of these in `dependencies`,
	/// `devDependencies` or `peerDependencies`.
	pub dependencies: Vec<String>,
	/// The folder has a `package.json`.
	pub package_json: bool,
}

impl Detect {
	fn is_empty(&self) -> bool {
		self.files.is_empty() && self.dependencies.is_empty() && !self.package_json
	}

	pub fn matches(&self, facts: &DirFacts) -> bool {
		if self.is_empty() {
			return false;
		}
		(self.files.is_empty() || self.files.iter().any(|file| facts.names.contains(file)))
			&& (self.dependencies.is_empty()
				|| self
					.dependencies
					.iter()
					.any(|name| facts.dependencies.contains(name)))
			&& (!self.package_json || facts.package_json.is_some())
	}
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Formatter {
	/// Reads the file on stdin and writes the result to stdout. `{file}` is
	/// replaced by the file's path.
	pub command: Vec<String>,
	pub languages: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snippet {
	pub prefix: String,
	pub description: String,
	/// Language ids; empty means every language.
	pub languages: Vec<String>,
	/// LSP snippet syntax: `$1`, `${1:default}`, `$0`.
	pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NamedCommand {
	pub name: String,
	pub command: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
	BuiltIn,
	/// A file in the user's config folder.
	User(String),
	/// A file in the project's `.rubric` folder.
	Project(Location),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
	/// The file name without `.toml`; the name used in overrides.
	pub id: String,
	pub file: ProfileFile,
	pub source: Source,
}

impl Profile {
	pub fn name(&self) -> &str {
		if self.file.name.is_empty() {
			&self.id
		} else {
			&self.file.name
		}
	}

	fn parse(id: &str, text: &str, source: Source) -> Result<Self, String> {
		let mut file: ProfileFile = toml::from_str(text).map_err(|err| err.to_string())?;
		if file.name.is_empty() {
			file.name = id.to_string();
		}
		for (name, server) in &file.lsp {
			if server.command.is_empty() {
				return Err(format!("lsp.{name}.command must name a program"));
			}
		}
		for command in &file.commands {
			if command.command.is_empty() {
				return Err(format!("command \"{}\" must name a program", command.name));
			}
		}
		Ok(Self {
			id: id.to_ascii_lowercase(),
			file,
			source,
		})
	}

	/// Snippets for a language.
	pub fn snippets_for<'a>(&'a self, language: &'a str) -> impl Iterator<Item = &'a Snippet> + 'a {
		self.file.snippets.iter().filter(move |snippet| {
			snippet.languages.is_empty() || snippet.languages.iter().any(|id| id == language)
		})
	}

	/// Everything this profile would run in `folder`, as shown in the trust
	/// prompt. The trust fingerprint is made from these lines, so trust is
	/// asked again when any of them changes.
	pub fn trust_lines(&self, facts: &DirFacts) -> Vec<String> {
		let mut lines = Vec::new();
		for (name, server) in &self.file.lsp {
			lines.push(format!(
				"Language server {name}: {}",
				server.command.join(" ")
			));
		}
		if let Some(formatter) = &self.file.formatter {
			lines.push(format!("Formatter: {}", formatter.command.join(" ")));
		}
		for command in &self.file.commands {
			lines.push(format!(
				"Command \"{}\": {}",
				command.name,
				command.command.join(" ")
			));
		}
		// Scripts that `npm run` and friends would start.
		if let Some(package) = &facts.package_json {
			let mut scripts: Vec<_> = package.scripts.iter().collect();
			scripts.sort();
			for (name, script) in scripts {
				lines.push(format!("package.json script \"{name}\": {script}"));
			}
		}
		lines
	}
}

/// The built-in profiles, most specific first.
pub fn built_in() -> Vec<Profile> {
	BUILT_IN
		.iter()
		.map(|(id, text)| {
			Profile::parse(id, text, Source::BuiltIn).expect("built-in profiles are valid")
		})
		.collect()
}

/// Profiles in a local folder of `*.toml` files (the user's profiles).
/// Broken files are reported and skipped.
pub fn load_user(dir: &Path) -> (Vec<Profile>, Vec<String>) {
	let mut profiles = Vec::new();
	let mut problems = Vec::new();
	let Ok(entries) = std::fs::read_dir(dir) else {
		return (profiles, problems);
	};
	let mut paths: Vec<_> = entries
		.filter_map(Result::ok)
		.map(|entry| entry.path())
		.filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
		.collect();
	paths.sort();
	for path in paths {
		let id = path
			.file_stem()
			.unwrap_or_default()
			.to_string_lossy()
			.into_owned();
		match std::fs::read_to_string(&path)
			.map_err(|err| err.to_string())
			.and_then(|text| Profile::parse(&id, &text, Source::User(path.display().to_string())))
		{
			Ok(profile) => profiles.push(profile),
			Err(err) => problems.push(format!("{}: {err}", path.display())),
		}
	}
	(profiles, problems)
}

/// Profiles in the project's `.rubric` folder. Reading them runs nothing;
/// what they define stays inactive until the folder is trusted.
pub async fn load_project(fs: &dyn FileSystem, root: &Location) -> (Vec<Profile>, Vec<String>) {
	let mut profiles = Vec::new();
	let mut problems = Vec::new();
	let dir = root.join(PROJECT_DIR);
	let Ok(entries) = fs.list(dir.path()).await else {
		return (profiles, problems);
	};
	let mut entries: Vec<_> = entries
		.into_iter()
		.filter(|entry| !entry.is_dir && entry.name.ends_with(".toml"))
		.collect();
	entries.sort_by(|a, b| a.name.cmp(&b.name));
	for entry in entries {
		let id = entry.name.trim_end_matches(".toml").to_string();
		let location = Location::new(root.host().clone(), entry.path.clone());
		let result = match fs.read(&entry.path).await {
			Ok(bytes) => String::from_utf8(bytes)
				.map_err(|_| "not UTF-8".to_string())
				.and_then(|text| Profile::parse(&id, &text, Source::Project(location))),
			Err(err) => Err(err.to_string()),
		};
		match result {
			Ok(profile) => profiles.push(profile),
			Err(err) => problems.push(format!("{}: {err}", entry.path)),
		}
	}
	(profiles, problems)
}

/// Every profile in detection order: project, then user, then built-in. A
/// later profile with the id of an earlier one is dropped, so a user or
/// project profile named `react` replaces the built-in one.
pub fn merge(
	project: Vec<Profile>,
	user: Vec<Profile>,
	built_in: Vec<Profile>,
) -> Vec<Arc<Profile>> {
	let mut seen = HashSet::new();
	project
		.into_iter()
		.chain(user)
		.chain(built_in)
		.filter(|profile| seen.insert(profile.id.clone()))
		.map(Arc::new)
		.collect()
}

/// What detection needs to know about one folder.
#[derive(Clone, Debug, Default)]
pub struct DirFacts {
	pub names: HashSet<String>,
	pub dependencies: HashSet<String>,
	pub package_json: Option<PackageJson>,
}

#[derive(Clone, Debug, Default)]
pub struct PackageJson {
	pub scripts: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawPackage {
	dependencies: BTreeMap<String, serde_json::Value>,
	#[serde(rename = "devDependencies")]
	dev_dependencies: BTreeMap<String, serde_json::Value>,
	#[serde(rename = "peerDependencies")]
	peer_dependencies: BTreeMap<String, serde_json::Value>,
	scripts: BTreeMap<String, serde_json::Value>,
}

pub async fn dir_facts(fs: &dyn FileSystem, dir: &Location) -> DirFacts {
	let mut facts = DirFacts::default();
	let Ok(entries) = fs.list(dir.path()).await else {
		return facts;
	};
	facts.names = entries.into_iter().map(|entry| entry.name).collect();
	if facts.names.contains("package.json") {
		let package = fs
			.read(dir.join("package.json").path())
			.await
			.ok()
			.and_then(|bytes| serde_json::from_slice::<RawPackage>(&bytes).ok())
			.unwrap_or_default();
		facts.dependencies = package
			.dependencies
			.keys()
			.chain(package.dev_dependencies.keys())
			.chain(package.peer_dependencies.keys())
			.cloned()
			.collect();
		facts.package_json = Some(PackageJson {
			scripts: package
				.scripts
				.into_iter()
				.filter_map(|(name, value)| value.as_str().map(|script| (name, script.to_string())))
				.collect(),
		});
	}
	facts
}

/// The profile of a file and the folder that owns it.
#[derive(Clone, Debug)]
pub struct Active {
	pub profile: Arc<Profile>,
	pub folder: Location,
	pub facts: Arc<DirFacts>,
}

/// The key of a folder in `profile_overrides`: the path for local folders,
/// `alias:/path` for remote ones.
pub fn override_key(location: &Location) -> String {
	match location.host() {
		Host::Local => location.path().to_string(),
		Host::Ssh(alias) => format!("{alias}:{}", location.path()),
	}
}

/// Finds profiles, keeping what it learned about folders until told to
/// forget.
#[derive(Default)]
pub struct Detector {
	facts: Mutex<HashMap<Location, Arc<DirFacts>>>,
}

impl Detector {
	pub fn new() -> Self {
		Self::default()
	}

	/// Forgets everything, after files changed.
	pub fn invalidate(&self) {
		self.facts.lock().clear();
	}

	async fn facts(&self, fs: &dyn FileSystem, dir: &Location) -> Arc<DirFacts> {
		if let Some(facts) = self.facts.lock().get(dir) {
			return facts.clone();
		}
		let facts = Arc::new(dir_facts(fs, dir).await);
		self.facts.lock().insert(dir.clone(), facts.clone());
		facts
	}

	/// The profile of `file`, searching from its folder up to `root`.
	pub async fn detect(
		&self,
		fs: &dyn FileSystem,
		file: &Location,
		root: &Location,
		profiles: &[Arc<Profile>],
		overrides: &BTreeMap<String, String>,
	) -> Option<Active> {
		if !file.starts_with(root) {
			return None;
		}
		let mut dir = file.parent()?;
		loop {
			if let Some(choice) = lookup_override(overrides, &dir) {
				if choice.eq_ignore_ascii_case(NONE) {
					return None;
				}
				if let Some(profile) = profiles
					.iter()
					.find(|profile| profile.id.eq_ignore_ascii_case(choice))
				{
					let facts = self.facts(fs, &dir).await;
					return Some(Active {
						profile: profile.clone(),
						folder: dir,
						facts,
					});
				}
				log::warn!("profile_overrides names an unknown profile: {choice}");
			}
			let facts = self.facts(fs, &dir).await;
			if let Some(profile) = profiles
				.iter()
				.find(|profile| profile.file.detect.matches(&facts))
			{
				return Some(Active {
					profile: profile.clone(),
					folder: dir,
					facts,
				});
			}
			if dir == *root {
				return None;
			}
			dir = dir.parent().filter(|parent| parent.starts_with(root))?;
		}
	}
}

fn lookup_override<'a>(overrides: &'a BTreeMap<String, String>, dir: &Location) -> Option<&'a str> {
	let key = override_key(dir);
	overrides
		.iter()
		.find(|(folder, _)| {
			let folder = folder.trim_end_matches(['/', '\\']);
			if dir.host().is_local() && cfg!(windows) {
				folder.eq_ignore_ascii_case(&key)
			} else {
				folder == key
			}
		})
		.map(|(_, profile)| profile.as_str())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn built_in_profiles_parse_in_order() {
		let ids: Vec<_> = built_in().into_iter().map(|profile| profile.id).collect();
		assert_eq!(ids, ["angular", "sveltekit", "react", "node"]);
	}

	#[test]
	fn user_profiles_replace_built_in_ones_by_id() {
		let user = Profile::parse(
			"react",
			"name = \"My React\"\n[detect]\ndependencies = [\"react\"]\n",
			Source::User("x".into()),
		)
		.unwrap();
		let merged = merge(Vec::new(), vec![user], built_in());
		assert_eq!(merged.len(), 4);
		assert_eq!(merged[0].name(), "My React");
	}

	#[test]
	fn broken_profiles_say_why() {
		let err = Profile::parse("x", "[lsp.a]\ncommand = []\n", Source::BuiltIn).unwrap_err();
		assert!(err.contains("lsp.a.command"), "{err}");
		let err = Profile::parse("x", "nme = 1\n", Source::BuiltIn).unwrap_err();
		assert!(err.contains("unknown field"), "{err}");
	}
}
