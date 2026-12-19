//! A reader for the parts of `~/.ssh/config` Rubric supports.
//!
//! Supported: `Host` blocks with patterns and negation, `Include`, and the
//! options `HostName`, `User`, `Port`, `IdentityFile`, `IdentitiesOnly`,
//! `IdentityAgent none`, `ProxyJump` and `UserKnownHostsFile`. Options that
//! change how a connection behaves but are not supported (such as
//! `ProxyCommand` or `Match`) produce a warning instead of being ignored
//! silently.
use std::path::{Path, PathBuf};

/// Options that matter for a connection but are not supported, with the
/// reason shown to the user.
const UNSUPPORTED: &[(&str, &str)] = &[
	("proxycommand", "use ProxyJump instead"),
	("certificatefile", "certificates are not supported"),
	("pkcs11provider", "smart cards are not supported"),
	("securitykeyprovider", "security keys are not supported"),
	("hostkeyalias", "host keys are checked under the host name"),
	("forwardagent", "agent forwarding is not supported"),
	("localforward", "port forwarding is not supported"),
	("remoteforward", "port forwarding is not supported"),
	("dynamicforward", "port forwarding is not supported"),
	("remotecommand", "Rubric runs its own commands"),
	("stricthostkeychecking", "Rubric always checks host keys"),
	(
		"globalknownhostsfile",
		"only the user's known_hosts files are read",
	),
];

/// One `Host` block: its patterns and options in file order.
#[derive(Clone, Debug)]
struct Block {
	patterns: Vec<String>,
	/// Unsupported `Match` blocks never apply.
	is_match: bool,
	options: Vec<(String, String, Origin)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
	pub file: PathBuf,
	pub line: usize,
}

/// A parsed `~/.ssh/config`, with its included files.
#[derive(Clone, Debug, Default)]
pub struct SshConfig {
	blocks: Vec<Block>,
	/// Problems found while reading, such as an unreadable include.
	pub problems: Vec<String>,
}

/// What the user typed in "Connect to host": an alias or `user@host:port`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
	pub user: Option<String>,
	pub host: String,
	pub port: Option<u16>,
}

impl Target {
	/// Parses `[user@]host[:port]`; IPv6 addresses go in brackets.
	pub fn parse(text: &str) -> Result<Self, String> {
		let text = text.trim();
		if text.is_empty() {
			return Err("Enter a host.".into());
		}
		if text.chars().any(char::is_whitespace) {
			return Err("A host cannot contain spaces.".into());
		}
		let (user, rest) = match text.rsplit_once('@') {
			Some((user, rest)) if !user.is_empty() => (Some(user.to_string()), rest),
			Some(_) => return Err("The user name before @ is empty.".into()),
			None => (None, text),
		};
		let (host, port) = if let Some(rest) = rest.strip_prefix('[') {
			let (host, after) = rest
				.split_once(']')
				.ok_or("An IPv6 address needs a closing ].")?;
			let port = match after.strip_prefix(':') {
				Some(port) => Some(port),
				None if after.is_empty() => None,
				None => return Err("Unexpected text after the address.".into()),
			};
			(host.to_string(), port)
		} else if rest.matches(':').count() > 1 {
			// A bare IPv6 address without a port.
			(rest.to_string(), None)
		} else {
			match rest.split_once(':') {
				Some((host, port)) => (host.to_string(), Some(port)),
				None => (rest.to_string(), None),
			}
		};
		if host.is_empty() {
			return Err("Enter a host name.".into());
		}
		let port = match port {
			Some(port) => Some(
				port.parse::<u16>()
					.ok()
					.filter(|port| *port > 0)
					.ok_or_else(|| format!("{port} is not a valid port."))?,
			),
			None => None,
		};
		Ok(Self { user, host, port })
	}
}

/// The settings for one connection, after reading the config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSettings {
	/// The name the user typed, used as the host's label.
	pub label: String,
	/// The name or address to connect to.
	pub host_name: String,
	pub port: u16,
	pub user: String,
	/// Key files to try, existing ones only.
	pub identity_files: Vec<PathBuf>,
	/// Only use the identity files, not every key in the agent.
	pub identities_only: bool,
	/// Ask the SSH agent for keys.
	pub use_agent: bool,
	/// Hosts to go through first, in order.
	pub proxy_jump: Vec<HostSettings>,
	/// known_hosts files; new keys are added to the first.
	pub known_hosts: Vec<PathBuf>,
	/// Options that were set but are not supported.
	pub warnings: Vec<String>,
}

impl HostSettings {
	/// `user@host:port`, for messages.
	pub fn describe(&self) -> String {
		if self.port == 22 {
			format!("{}@{}", self.user, self.host_name)
		} else {
			format!("{}@{}:{}", self.user, self.host_name, self.port)
		}
	}
}

/// Where the user's SSH files live.
#[derive(Clone, Debug)]
pub struct SshPaths {
	pub home: PathBuf,
	pub local_user: String,
}

impl SshPaths {
	pub fn detect() -> Option<Self> {
		let home = dirs::home_dir()?;
		let local_user = std::env::var("USERNAME")
			.or_else(|_| std::env::var("USER"))
			.unwrap_or_else(|_| "root".into());
		Some(Self { home, local_user })
	}

	pub fn ssh_dir(&self) -> PathBuf {
		self.home.join(".ssh")
	}

	pub fn config_file(&self) -> PathBuf {
		self.ssh_dir().join("config")
	}

	/// Expands `~` and the `%d`, `%u`, `%h`, `%r`, `%p` and `%%` tokens.
	fn expand(&self, value: &str, host: &str, user: &str, port: u16) -> PathBuf {
		let mut out = String::new();
		let mut chars = value.chars().peekable();
		if value.starts_with("~/") || value.starts_with("~\\") || value == "~" {
			out.push_str(&self.home.to_string_lossy());
			chars.next();
		}
		while let Some(c) = chars.next() {
			if c != '%' {
				out.push(c);
				continue;
			}
			match chars.next() {
				Some('d') => out.push_str(&self.home.to_string_lossy()),
				Some('u') => out.push_str(&self.local_user),
				Some('h') => out.push_str(host),
				Some('r') => out.push_str(user),
				Some('p') => out.push_str(&port.to_string()),
				Some('%') => out.push('%'),
				Some(other) => {
					out.push('%');
					out.push(other);
				}
				None => out.push('%'),
			}
		}
		let path = PathBuf::from(out);
		if path.is_relative() {
			self.ssh_dir().join(path)
		} else {
			path
		}
	}
}

/// Splits a config line into keyword and value. Handles `Key value`,
/// `Key=value` and double quotes.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
	let line = line.trim();
	if line.is_empty() || line.starts_with('#') {
		return None;
	}
	let cut = line
		.find(|c: char| c.is_whitespace() || c == '=')
		.unwrap_or(line.len());
	let keyword = line[..cut].to_ascii_lowercase();
	let mut rest = line[cut..].trim_start();
	if let Some(after) = rest.strip_prefix('=') {
		rest = after.trim_start();
	}
	let mut values = Vec::new();
	let mut current = String::new();
	let mut quoted = false;
	let mut has_value = false;
	for c in rest.chars() {
		match c {
			'"' => {
				quoted = !quoted;
				has_value = true;
			}
			c if c.is_whitespace() && !quoted => {
				if has_value {
					values.push(std::mem::take(&mut current));
					has_value = false;
				}
			}
			c => {
				current.push(c);
				has_value = true;
			}
		}
	}
	if has_value {
		values.push(current);
	}
	Some((keyword, values))
}

/// Matches an ssh_config pattern with `*` and `?`, ignoring case.
fn glob_match(pattern: &str, text: &str) -> bool {
	let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
	let text: Vec<char> = text.to_lowercase().chars().collect();
	let (mut p, mut t) = (0, 0);
	let mut star: Option<(usize, usize)> = None;
	while t < text.len() {
		if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
			p += 1;
			t += 1;
		} else if p < pattern.len() && pattern[p] == '*' {
			star = Some((p, t));
			p += 1;
		} else if let Some((star_p, star_t)) = star {
			p = star_p + 1;
			t = star_t + 1;
			star = Some((star_p, star_t + 1));
		} else {
			return false;
		}
	}
	while p < pattern.len() && pattern[p] == '*' {
		p += 1;
	}
	p == pattern.len()
}

/// Whether a `Host` line's patterns match a host: one positive match and no
/// negated match.
fn host_matches(patterns: &[String], host: &str) -> bool {
	let mut matched = false;
	for pattern in patterns {
		for pattern in pattern.split(',') {
			if let Some(negated) = pattern.strip_prefix('!') {
				if glob_match(negated, host) {
					return false;
				}
			} else if glob_match(pattern, host) {
				matched = true;
			}
		}
	}
	matched
}

impl SshConfig {
	/// Reads `~/.ssh/config`. A missing file is an empty config.
	pub fn load(paths: &SshPaths) -> Self {
		let mut config = Self::default();
		let file = paths.config_file();
		if let Ok(text) = std::fs::read_to_string(&file) {
			config.read(&text, &file, paths, 0, None);
		}
		config
	}

	/// Parses config text, for tests and for the main file.
	pub fn parse(text: &str, file: &Path, paths: &SshPaths) -> Self {
		let mut config = Self::default();
		config.read(text, file, paths, 0, None);
		config
	}

	fn read(
		&mut self,
		text: &str,
		file: &Path,
		paths: &SshPaths,
		depth: usize,
		mut block: Option<usize>,
	) -> Option<usize> {
		for (index, line) in text.lines().enumerate() {
			let Some((keyword, values)) = split_line(line) else {
				continue;
			};
			let origin = Origin {
				file: file.to_path_buf(),
				line: index + 1,
			};
			match keyword.as_str() {
				"host" => {
					self.blocks.push(Block {
						patterns: values,
						is_match: false,
						options: Vec::new(),
					});
					block = Some(self.blocks.len() - 1);
				}
				"match" => {
					self.blocks.push(Block {
						patterns: Vec::new(),
						is_match: true,
						options: Vec::new(),
					});
					block = Some(self.blocks.len() - 1);
					self.problems.push(format!(
						"{}:{}: Match blocks are not supported and are skipped",
						file.display(),
						index + 1
					));
				}
				"include" => {
					if depth >= 8 {
						self.problems.push(format!(
							"{}:{}: Include nests too deep",
							file.display(),
							index + 1
						));
						continue;
					}
					for value in values {
						for included in expand_include(&value, paths) {
							match std::fs::read_to_string(&included) {
								Ok(text) => {
									block = self.read(&text, &included, paths, depth + 1, block);
								}
								Err(err) => self
									.problems
									.push(format!("{}: cannot read: {err}", included.display())),
							}
						}
					}
				}
				_ => {
					let value = values.join(" ");
					let index = match block {
						Some(index) => index,
						None => {
							// Options before the first Host line apply to every host.
							self.blocks.push(Block {
								patterns: vec!["*".into()],
								is_match: false,
								options: Vec::new(),
							});
							self.blocks.len() - 1
						}
					};
					block = Some(index);
					self.blocks[index].options.push((keyword, value, origin));
				}
			}
		}
		block
	}

	/// The aliases from `Host` lines that name one host (no wildcards).
	pub fn aliases(&self) -> Vec<String> {
		let mut aliases = Vec::new();
		for block in self.blocks.iter().filter(|block| !block.is_match) {
			for pattern in &block.patterns {
				for name in pattern.split(',') {
					if !name.is_empty()
						&& !name.contains(['*', '?', '!'])
						&& !aliases.contains(&name.to_string())
					{
						aliases.push(name.to_string());
					}
				}
			}
		}
		aliases
	}

	/// The first value of each option for `host`, plus all identity files.
	fn options_for(&self, host: &str) -> Vec<(String, String, Origin)> {
		let mut found: Vec<(String, String, Origin)> = Vec::new();
		for block in &self.blocks {
			if block.is_match || !host_matches(&block.patterns, host) {
				continue;
			}
			for (keyword, value, origin) in &block.options {
				let repeatable = keyword == "identityfile";
				if repeatable || !found.iter().any(|(seen, _, _)| seen == keyword) {
					found.push((keyword.clone(), value.clone(), origin.clone()));
				}
			}
		}
		found
	}

	/// Resolves what the user typed into connection settings.
	pub fn resolve(&self, input: &str, paths: &SshPaths) -> Result<HostSettings, String> {
		self.resolve_depth(input, paths, 0)
	}

	fn resolve_depth(
		&self,
		input: &str,
		paths: &SshPaths,
		depth: usize,
	) -> Result<HostSettings, String> {
		let target = Target::parse(input)?;
		let options = self.options_for(&target.host);
		let get = |name: &str| {
			options
				.iter()
				.find(|(keyword, _, _)| keyword == name)
				.map(|(_, value, _)| value.clone())
		};
		let host_name = get("hostname")
			.map(|value| value.replace("%h", &target.host))
			.unwrap_or_else(|| target.host.clone());
		let port = match target.port {
			Some(port) => port,
			None => match get("port") {
				Some(port) => port
					.parse()
					.map_err(|_| format!("Port {port} in the SSH config is not a number."))?,
				None => 22,
			},
		};
		let user = target
			.user
			.clone()
			.or_else(|| get("user"))
			.unwrap_or_else(|| paths.local_user.clone());

		let mut warnings = Vec::new();
		for (keyword, _, origin) in &options {
			if let Some((_, reason)) = UNSUPPORTED.iter().find(|(name, _)| name == keyword) {
				warnings.push(format!(
					"{} (line {} of {}) is not supported: {reason}.",
					display_keyword(keyword),
					origin.line,
					origin
						.file
						.file_name()
						.map(|name| name.to_string_lossy().into_owned())
						.unwrap_or_default()
				));
			}
		}

		let mut identity_files: Vec<PathBuf> = options
			.iter()
			.filter(|(keyword, _, _)| keyword == "identityfile")
			.filter(|(_, value, _)| !value.eq_ignore_ascii_case("none"))
			.map(|(_, value, _)| paths.expand(value, &host_name, &user, port))
			.collect();
		let explicit = !identity_files.is_empty();
		if !explicit {
			identity_files = ["id_ed25519", "id_ecdsa", "id_rsa"]
				.iter()
				.map(|name| paths.ssh_dir().join(name))
				.collect();
		}
		let missing: Vec<PathBuf> = identity_files
			.iter()
			.filter(|path| !path.is_file())
			.cloned()
			.collect();
		if explicit {
			for path in &missing {
				warnings.push(format!("The key file {} does not exist.", path.display()));
			}
		}
		identity_files.retain(|path| path.is_file());

		let identities_only = get("identitiesonly").is_some_and(|value| is_yes(&value));
		let use_agent =
			get("identityagent").is_none_or(|value| !value.eq_ignore_ascii_case("none"));
		if let Some(agent) = get("identityagent")
			&& !agent.eq_ignore_ascii_case("none")
			&& agent != "SSH_AUTH_SOCK"
			&& agent != "$SSH_AUTH_SOCK"
		{
			warnings.push(format!(
				"IdentityAgent {agent} is not supported; the default agent is used."
			));
		}

		let known_hosts = match get("userknownhostsfile") {
			Some(value) => value
				.split_whitespace()
				.filter(|value| !value.eq_ignore_ascii_case("none"))
				.map(|value| paths.expand(value, &host_name, &user, port))
				.collect(),
			None => vec![
				paths.ssh_dir().join("known_hosts"),
				paths.ssh_dir().join("known_hosts2"),
			],
		};

		let mut proxy_jump = Vec::new();
		if let Some(jumps) = get("proxyjump")
			&& !jumps.eq_ignore_ascii_case("none")
		{
			if depth >= 4 {
				return Err("ProxyJump goes through too many hosts.".into());
			}
			for jump in jumps.split(',') {
				let jump = jump.trim();
				let jump = jump.strip_prefix("ssh://").unwrap_or(jump);
				let mut settings = self.resolve_depth(jump, paths, depth + 1)?;
				// A jump host's own jumps are not followed, as in OpenSSH.
				settings.proxy_jump.clear();
				proxy_jump.push(settings);
			}
		}

		Ok(HostSettings {
			label: input.trim().to_string(),
			host_name,
			port,
			user,
			identity_files,
			identities_only,
			use_agent,
			proxy_jump,
			known_hosts,
			warnings,
		})
	}
}

fn is_yes(value: &str) -> bool {
	matches!(value.to_ascii_lowercase().as_str(), "yes" | "true")
}

fn display_keyword(keyword: &str) -> &'static str {
	match keyword {
		"proxycommand" => "ProxyCommand",
		"certificatefile" => "CertificateFile",
		"pkcs11provider" => "PKCS11Provider",
		"securitykeyprovider" => "SecurityKeyProvider",
		"hostkeyalias" => "HostKeyAlias",
		"forwardagent" => "ForwardAgent",
		"localforward" => "LocalForward",
		"remoteforward" => "RemoteForward",
		"dynamicforward" => "DynamicForward",
		"remotecommand" => "RemoteCommand",
		"stricthostkeychecking" => "StrictHostKeyChecking",
		"globalknownhostsfile" => "GlobalKnownHostsFile",
		_ => "An option",
	}
}

/// Expands an `Include` value: relative paths are under `~/.ssh`, and the
/// file name may contain `*` and `?`.
fn expand_include(value: &str, paths: &SshPaths) -> Vec<PathBuf> {
	let path = paths.expand(value, "", "", 22);
	let name = path
		.file_name()
		.map(|name| name.to_string_lossy().into_owned())
		.unwrap_or_default();
	if !name.contains(['*', '?']) {
		return vec![path];
	}
	let Some(dir) = path.parent() else {
		return Vec::new();
	};
	let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
		.map(|read| {
			read.flatten()
				.map(|entry| entry.path())
				.filter(|path| {
					path.is_file()
						&& path
							.file_name()
							.is_some_and(|file| glob_match(&name, &file.to_string_lossy()))
				})
				.collect()
		})
		.unwrap_or_default();
	found.sort();
	found
}

#[cfg(test)]
mod tests {
	use super::*;

	fn paths(home: &Path) -> SshPaths {
		SshPaths {
			home: home.to_path_buf(),
			local_user: "yerel".into(),
		}
	}

	#[test]
	fn targets_parse() {
		assert_eq!(
			Target::parse("deploy@example.com:2222").unwrap(),
			Target {
				user: Some("deploy".into()),
				host: "example.com".into(),
				port: Some(2222),
			}
		);
		assert_eq!(Target::parse("box").unwrap().host, "box");
		assert_eq!(
			Target::parse("me@[::1]:22").unwrap(),
			Target {
				user: Some("me".into()),
				host: "::1".into(),
				port: Some(22),
			}
		);
		assert_eq!(Target::parse("fe80::1").unwrap().host, "fe80::1");
		assert!(Target::parse("host:99999").is_err());
		assert!(Target::parse("@host").is_err());
		assert!(Target::parse("two words").is_err());
	}

	#[test]
	fn patterns_match_like_openssh() {
		assert!(glob_match("*.example.com", "web.EXAMPLE.com"));
		assert!(glob_match("web?", "web1"));
		assert!(!glob_match("web?", "web12"));
		assert!(host_matches(&["*".into(), "!secret".into()], "public"));
		assert!(!host_matches(&["*".into(), "!secret".into()], "secret"));
		assert!(host_matches(&["a,b".into()], "b"));
	}

	#[test]
	fn resolves_aliases_with_first_value_winning() {
		let home = tempfile::tempdir().unwrap();
		let ssh = home.path().join(".ssh");
		std::fs::create_dir_all(&ssh).unwrap();
		std::fs::write(ssh.join("work_key"), "key").unwrap();
		let text = "\
# Comment
User everyone

Host dev dev-alias
	HostName 10.0.0.5
	Port=2200
	IdentityFile ~/.ssh/work_key
	IdentityFile ~/.ssh/missing_key
	IdentitiesOnly yes
	ForwardAgent yes

Host jump
	HostName jump.example.com
	User hop

Host behind
	HostName 192.168.1.9
	ProxyJump jump,other@second:2022

Host *
	User fallback
	Port 22
	IdentityAgent none
";
		let paths = paths(home.path());
		let config = SshConfig::parse(text, &ssh.join("config"), &paths);
		assert_eq!(config.aliases(), ["dev", "dev-alias", "jump", "behind"]);

		let dev = config.resolve("dev", &paths).unwrap();
		assert_eq!(dev.host_name, "10.0.0.5");
		assert_eq!(dev.port, 2200);
		assert_eq!(dev.user, "everyone", "options before any Host apply first");
		assert_eq!(dev.identity_files, vec![ssh.join("work_key")]);
		assert!(dev.identities_only);
		assert!(!dev.use_agent);
		assert!(dev.warnings.iter().any(|w| w.contains("ForwardAgent")));
		assert!(dev.warnings.iter().any(|w| w.contains("missing_key")));
		assert_eq!(dev.known_hosts[0], ssh.join("known_hosts"));

		// The typed user and port win over the config.
		let typed = config.resolve("root@dev:23", &paths).unwrap();
		assert_eq!((typed.user.as_str(), typed.port), ("root", 23));

		let behind = config.resolve("behind", &paths).unwrap();
		assert_eq!(behind.proxy_jump.len(), 2);
		assert_eq!(behind.proxy_jump[0].host_name, "jump.example.com");
		assert_eq!(behind.proxy_jump[0].user, "everyone");
		assert_eq!(behind.proxy_jump[1].user, "other");
		assert_eq!(behind.proxy_jump[1].port, 2022);

		let unknown = config.resolve("plain.example.org", &paths).unwrap();
		assert_eq!(unknown.host_name, "plain.example.org");
		assert!(unknown.identity_files.is_empty(), "no default keys exist");
	}

	#[test]
	fn includes_and_match_blocks() {
		let home = tempfile::tempdir().unwrap();
		let ssh = home.path().join(".ssh");
		std::fs::create_dir_all(ssh.join("conf.d")).unwrap();
		std::fs::write(
			ssh.join("conf.d").join("10-servers.conf"),
			"Host db\n\tHostName db.internal\n\tProxyCommand nc %h %p\n",
		)
		.unwrap();
		let text = "Include conf.d/*.conf\nMatch exec \"true\"\n\tUser matched\nHost web\n\tHostName web.internal\n";
		let paths = paths(home.path());
		let config = SshConfig::parse(text, &ssh.join("config"), &paths);
		assert_eq!(config.aliases(), ["db", "web"]);
		let db = config.resolve("db", &paths).unwrap();
		assert_eq!(db.host_name, "db.internal");
		assert_eq!(db.user, "yerel", "the Match block is skipped");
		assert!(db.warnings.iter().any(|w| w.contains("ProxyCommand")));
		assert!(config.problems.iter().any(|p| p.contains("Match")));
	}
}
