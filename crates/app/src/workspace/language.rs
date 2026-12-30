//! Profiles, trust and language servers for the open files.
//!
//! Each buffer gets the profile of the folder that owns it. A profile's
//! language servers, formatter, named commands and project tools only work
//! once that folder is trusted; servers from the user's config work
//! everywhere. Servers keep running when the user switches files.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::RopeExt as _;
use gpui_kit::{AppContext as _, Context, Entity, SharedString, Window};
use rubric_core::ai::{AiCompletion, AiStatus, Policy};
use rubric_core::config::LspServerConfig;
use rubric_core::fs::{CommandSpec, FileSystem};
use rubric_core::location::{Host, Location};
use rubric_core::lsp::{
	self, Encoding, LineIndex, LspManager, ManagerEvent, RestartPolicy, Server, ServerKey,
	ServerSpec, ServerStatus,
};
use rubric_core::profile::{self, Active, Detector, Profile};
use rubric_core::runtime;
use rubric_core::trust::{self, TrustState, TrustStore};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::Workspace;
use crate::actions::{PaletteEntry, RunProfileCommand, entry};
use crate::buffer::Buffer;
use crate::output::{OutputEvent, OutputPanel};
use crate::prompts::{self, Choice};

/// Runs after the user trusts a folder.
type AfterTrust = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// What a buffer's profile is, as the status bar shows it.
#[derive(Clone)]
pub(super) struct BufferProfile {
	pub active: Active,
	pub trust: TrustState,
	/// What trusting the folder allows, as shown in the prompt.
	pub lines: Vec<String>,
}

impl BufferProfile {
	pub fn trusted(&self) -> bool {
		self.trust == TrustState::Trusted
	}
}

pub(super) struct Tools {
	pub manager: Arc<LspManager>,
	detector: Arc<Detector>,
	profiles: Vec<Arc<Profile>>,
	pub problems: Vec<String>,
	trust: TrustStore,
	user_profiles_dir: Option<PathBuf>,
	/// By buffer id.
	pub buffers: HashMap<u64, Option<BufferProfile>>,
	reported: HashSet<String>,
	pub statuses: HashMap<ServerKey, ServerStatus>,
	pub output: Entity<OutputPanel>,
	pub output_visible: bool,
	/// AI completion, when configured, and which files it may see.
	ai: Option<AiCompletion>,
	ai_policy: Arc<Policy>,
}

impl Tools {
	pub fn new<T: 'static>(
		data_dir: Option<PathBuf>,
		window: &mut Window,
		cx: &mut Context<T>,
	) -> (Self, tokio::sync::mpsc::UnboundedReceiver<ManagerEvent>) {
		let _ = window;
		let (manager, events) = LspManager::new(RestartPolicy::default());
		let trust = match &data_dir {
			Some(dir) => TrustStore::load(&dir.join(trust::FILE_NAME)),
			None => TrustStore::in_memory(),
		};
		let output = cx.new(|_| OutputPanel::new());
		(
			Self {
				manager,
				detector: Arc::new(Detector::new()),
				profiles: profile::merge(Vec::new(), Vec::new(), profile::built_in()),
				problems: Vec::new(),
				trust,
				user_profiles_dir: data_dir.map(|dir| dir.join(profile::USER_DIR)),
				buffers: HashMap::new(),
				reported: HashSet::new(),
				statuses: HashMap::new(),
				output,
				output_visible: false,
				ai: None,
				ai_policy: Arc::new(Policy::new(&[]).expect("no patterns")),
			},
			events,
		)
	}
}

fn node_bin(folder: &Location) -> String {
	let modules = folder.join("node_modules");
	modules.join(".bin").path().to_string()
}

impl Workspace {
	pub(super) fn start_tools(
		&mut self,
		mut events: tokio::sync::mpsc::UnboundedReceiver<ManagerEvent>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		cx.spawn_in(window, async move |this, cx| {
			while let Some(event) = events.recv().await {
				if this
					.update_in(cx, |this, window, cx| this.on_lsp_event(event, window, cx))
					.is_err()
				{
					break;
				}
			}
		})
		.detach();
		let subscription = cx.subscribe_in(
			&self.tools.output.clone(),
			window,
			|this, _, event: &OutputEvent, _, cx| match event {
				OutputEvent::Close => {
					this.tools.output_visible = false;
					cx.notify();
				}
			},
		);
		self._subscriptions.push(subscription);
	}

	/// Sets up AI completion from the config. Off unless the config turns
	/// it on; the key comes from the environment variable it names.
	pub(super) fn configure_ai(&mut self, cx: &mut Context<Self>) {
		self.tools.ai = None;
		let config = &self.config.ai;
		match Policy::new(&config.exclude) {
			Ok(policy) => self.tools.ai_policy = Arc::new(policy),
			Err(err) => {
				self.show_notice(format!("AI completion is off: {err:#}"), true, cx);
				return;
			}
		}
		match AiCompletion::from_config(config, |name| std::env::var(name).ok()) {
			Ok(ai) => self.tools.ai = ai,
			Err(err) => self.show_notice(format!("AI completion is off: {err:#}"), true, cx),
		}
	}

	/// The AI item of the status bar: `None` when AI completion is off.
	pub(super) fn ai_summary(&self, cx: &gpui_kit::App) -> Option<(SharedString, bool)> {
		let ai = self.tools.ai.as_ref()?;
		if let AiStatus::Failed(message) = ai.status() {
			let short: String = message.chars().take(48).collect();
			return Some((format!("AI: {short}").into(), true));
		}
		let excluded = self
			.active_buffer()
			.is_some_and(|buffer| !buffer.read(cx).tools.has_ai());
		Some((
			if excluded {
				"AI: off for this file"
			} else {
				"AI"
			}
			.into(),
			false,
		))
	}

	/// Whether the active buffer gets AI suggestions, for tests.
	pub fn ai_active(&self, cx: &gpui_kit::App) -> bool {
		self.active_buffer()
			.is_some_and(|buffer| buffer.read(cx).tools.has_ai())
	}

	/// The profile of the active buffer.
	pub(super) fn active_profile(&self, cx: &gpui_kit::App) -> Option<&BufferProfile> {
		let id = self.active_buffer()?.read(cx).id;
		self.tools.buffers.get(&id)?.as_ref()
	}

	/// The name of the active file's profile, for tests and the status bar.
	pub fn profile_name(&self, cx: &gpui_kit::App) -> Option<String> {
		self.active_profile(cx)
			.map(|profile| profile.active.profile.name().to_string())
	}

	/// Whether the active file's profile folder is trusted.
	pub fn profile_trusted(&self, cx: &gpui_kit::App) -> Option<bool> {
		self.active_profile(cx).map(BufferProfile::trusted)
	}

	pub fn output(&self) -> &Entity<OutputPanel> {
		&self.tools.output
	}

	pub fn output_visible(&self) -> bool {
		self.tools.output_visible
	}

	pub fn lsp_manager(&self) -> &Arc<LspManager> {
		&self.tools.manager
	}

	/// The named commands of the active file's profile.
	pub fn profile_command_names(&self, cx: &gpui_kit::App) -> Vec<String> {
		self.active_profile(cx)
			.map(|profile| {
				profile
					.active
					.profile
					.file
					.commands
					.iter()
					.map(|command| command.name.clone())
					.collect()
			})
			.unwrap_or_default()
	}

	/// Profile commands for the palette.
	pub(super) fn profile_palette_entries(&self, cx: &gpui_kit::App) -> Vec<PaletteEntry> {
		let Some(profile) = self.active_profile(cx) else {
			return Vec::new();
		};
		let name = profile.active.profile.name().to_string();
		profile
			.active
			.profile
			.file
			.commands
			.iter()
			.map(|command| {
				entry(
					format!("{name}: {}", command.name),
					RunProfileCommand {
						name: command.name.clone(),
					},
				)
			})
			.collect()
	}

	/// Loads the user and project profiles again and redoes every buffer.
	pub(super) fn reload_profiles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let (user, mut problems) = match &self.tools.user_profiles_dir {
			Some(dir) => profile::load_user(dir),
			None => (Vec::new(), Vec::new()),
		};
		let root = self.root(cx);
		let fs = root.as_ref().and_then(|root| self.fs_for(root.host()));
		cx.spawn_in(window, async move |this, cx| {
			let project =
				match (root, fs) {
					(Some(root), Some(fs)) => runtime::spawn(async move {
						Ok(profile::load_project(fs.as_ref(), &root).await)
					})
					.await
					.unwrap_or_default(),
					_ => (Vec::new(), Vec::new()),
				};
			this.update_in(cx, |this, window, cx| {
				problems.extend(project.1);
				for problem in &problems {
					log::warn!("profile: {problem}");
				}
				if let Some(first) = problems.first() {
					this.show_notice(format!("A profile could not be read: {first}"), true, cx);
				}
				this.tools.problems = problems;
				this.tools.profiles = profile::merge(project.0, user, profile::built_in());
				this.tools.detector.invalidate();
				this.refresh_all_tools(window, cx);
			})
			.ok();
		})
		.detach();
	}

	pub(super) fn refresh_all_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		for buffer in self.buffers.clone() {
			self.refresh_tools(buffer, window, cx);
		}
	}

	/// Finds the buffer's profile and attaches the language servers it
	/// gets.
	pub(super) fn refresh_tools(
		&mut self,
		buffer: Entity<Buffer>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let (id, location, language) = {
			let buffer = buffer.read(cx);
			(buffer.id, buffer.location.clone(), buffer.language)
		};
		let Some(location) = location else {
			// Untitled text: only the private key check applies.
			let ai = self.tools.ai.clone();
			buffer.read(cx).tools.set_ai(ai);
			self.tools.buffers.insert(id, None);
			return;
		};
		let Some(fs) = self.fs_for(location.host()) else {
			return;
		};
		let root = self
			.root(cx)
			.filter(|root| location.starts_with(root))
			.or_else(|| location.parent());
		let Some(root) = root else {
			return;
		};
		let detector = self.tools.detector.clone();
		let profiles = self.tools.profiles.clone();
		let overrides = self.config.profile_overrides.clone();
		let user_servers = self.config.lsp.clone();
		let ai = self.tools.ai.clone();
		let policy = self.tools.ai_policy.clone();
		let project = self
			.root(cx)
			.filter(|project| location.starts_with(project));
		// Nothing is sent until the policy has looked at the file.
		buffer.read(cx).tools.set_ai(None);
		cx.spawn_in(window, async move |this, cx| {
			let found = {
				let fs = fs.clone();
				let location = location.clone();
				let root = root.clone();
				runtime::spawn(async move {
					let ai = match ai {
						Some(ai)
							if policy
								.allows(fs.as_ref(), &location, project.as_ref())
								.await =>
						{
							Some(ai)
						}
						_ => None,
					};
					let active = detector
						.detect(fs.as_ref(), &location, &root, &profiles, &overrides)
						.await;
					// The project folder of servers with root markers.
					let mut marker_roots = HashMap::new();
					for (name, server) in &user_servers {
						if server.root_markers.is_empty() {
							continue;
						}
						let mut dir = location.parent();
						while let Some(current) = dir {
							if !current.starts_with(&root) {
								break;
							}
							let facts = profile::dir_facts(fs.as_ref(), &current).await;
							if server
								.root_markers
								.iter()
								.any(|marker| facts.names.contains(marker))
							{
								marker_roots.insert(name.clone(), current.clone());
								break;
							}
							if current == root {
								break;
							}
							dir = current.parent();
						}
					}
					Ok((active, marker_roots, ai))
				})
				.await
			};
			let Ok((active, marker_roots, ai)) = found else {
				return;
			};
			this.update_in(cx, |this, _, cx| {
				// The buffer may have closed or moved meanwhile.
				if buffer.read(cx).location.as_ref() != Some(&location) {
					return;
				}
				let profile = active.map(|active| {
					let lines = active.profile.trust_lines(&active.facts);
					let print = trust::fingerprint(&lines);
					let trust = this.tools.trust.state(&active.folder, &print);
					BufferProfile {
						active,
						trust,
						lines,
					}
				});
				let servers = this.servers_for(
					&location,
					language.id,
					profile.as_ref(),
					&root,
					&marker_roots,
					fs.clone(),
				);
				let snippets = profile
					.as_ref()
					.filter(|profile| {
						profile.trusted()
							|| !matches!(profile.active.profile.source, profile::Source::Project(_))
					})
					.map(|profile| {
						profile
							.active
							.profile
							.snippets_for(language.id)
							.cloned()
							.collect()
					})
					.unwrap_or_default();
				buffer.update(cx, |buffer, cx| {
					let text = buffer.editor.read(cx).text().clone();
					buffer.tools.set_servers(servers.clone(), &text);
					buffer.tools.set_snippets(snippets);
					buffer.tools.set_ai(ai);
					if servers.is_empty() {
						buffer.clear_diagnostics(cx);
					}
				});
				this.tools.buffers.insert(id, profile);
				cx.notify();
			})
			.ok();
		})
		.detach();
	}

	/// The language servers a file gets: its trusted profile's, then the
	/// user's config (which wins on the same name).
	fn servers_for(
		&mut self,
		location: &Location,
		language: &str,
		profile: Option<&BufferProfile>,
		root: &Location,
		marker_roots: &HashMap<String, Location>,
		fs: Arc<dyn FileSystem>,
	) -> Vec<Arc<Server>> {
		let mut configs: BTreeMap<String, (LspServerConfig, Option<Location>)> = BTreeMap::new();
		let trusted = profile.filter(|profile| profile.trusted());
		if let Some(profile) = trusted {
			for (name, server) in &profile.active.profile.file.lsp {
				configs.insert(
					name.clone(),
					(server.clone(), Some(profile.active.folder.clone())),
				);
			}
		}
		for (name, server) in &self.config.lsp {
			configs.insert(
				name.clone(),
				(server.clone(), marker_roots.get(name).cloned()),
			);
		}
		let mut servers = Vec::new();
		for (name, (config, server_root)) in configs {
			if !config.languages.iter().any(|id| id == language) || config.command.is_empty() {
				continue;
			}
			let folder = server_root
				.or_else(|| profile.map(|profile| profile.active.folder.clone()))
				.unwrap_or_else(|| root.clone());
			// Tools in the project's node_modules only for trusted folders.
			let extra_path = match trusted {
				Some(profile) if folder.starts_with(&profile.active.folder) => {
					vec![node_bin(&profile.active.folder)]
				}
				_ => Vec::new(),
			};
			let key = ServerKey {
				host: location.host().clone(),
				root: folder.path().to_string(),
				name: name.clone(),
			};
			let spec = ServerSpec {
				name,
				config,
				extra_path,
			};
			servers.push(self.tools.manager.server(key, spec, fs.clone()));
		}
		servers
	}

	fn on_lsp_event(&mut self, event: ManagerEvent, _window: &mut Window, cx: &mut Context<Self>) {
		match event {
			ManagerEvent::Diagnostics {
				host,
				server,
				encoding,
				params,
			} => {
				let Some(location) = lsp::from_uri(&params.uri, &host) else {
					return;
				};
				for buffer in self.buffers.clone() {
					let matches = buffer
						.read(cx)
						.location
						.as_ref()
						.is_some_and(|open| lsp::same_file(open, &location));
					if matches {
						let diagnostics = params.diagnostics.clone();
						buffer.update(cx, |buffer, cx| {
							buffer.set_diagnostics(&server, encoding, diagnostics, cx)
						});
					}
				}
				cx.notify();
			}
			ManagerEvent::Status { key, status } => {
				match &status {
					ServerStatus::Missing { program, install } => {
						if self
							.tools
							.reported
							.insert(format!("{}:{program}", key.host))
						{
							let text = match install {
								Some(install) => format!(
									"{program} is not installed. Install it with: {install}"
								),
								None => format!("{program} is not installed or not on PATH."),
							};
							self.show_notice(text, false, cx);
						}
					}
					ServerStatus::Failed(message) => self.show_notice(message.clone(), true, cx),
					_ => {}
				}
				self.tools.statuses.insert(key, status);
				cx.notify();
			}
			ManagerEvent::Message(text) => self.show_notice(text, true, cx),
		}
	}

	/// A short summary of the active file's servers for the status bar.
	pub(super) fn server_summary(&self, cx: &gpui_kit::App) -> Option<SharedString> {
		let buffer = self.active_buffer()?.read(cx);
		let servers = buffer.tools.servers();
		if servers.is_empty() {
			return None;
		}
		let mut parts = Vec::new();
		for server in servers {
			let label = match server.status() {
				ServerStatus::Running => continue,
				ServerStatus::Starting => "starting",
				ServerStatus::Restarting { .. } => "restarting",
				ServerStatus::Missing { .. } => "not installed",
				ServerStatus::Failed(_) => "stopped",
				ServerStatus::Stopped => "stopped",
			};
			parts.push(format!("{}: {label}", server.key().name));
		}
		let (errors, warnings) = buffer.diagnostic_counts();
		if errors > 0 {
			parts.push(format!(
				"{errors} error{}",
				if errors == 1 { "" } else { "s" }
			));
		}
		if warnings > 0 {
			parts.push(format!(
				"{warnings} warning{}",
				if warnings == 1 { "" } else { "s" }
			));
		}
		(!parts.is_empty()).then(|| parts.join(", ").into())
	}

	/// Asks to trust the active file's profile folder, showing exactly what
	/// would run. `then` runs after the user trusts it.
	pub(super) fn prompt_trust(
		&mut self,
		then: Option<AfterTrust>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(profile) = self.active_profile(cx).cloned() else {
			self.show_notice("The active file has no profile.", false, cx);
			return;
		};
		if profile.trusted() {
			if let Some(then) = then {
				then(self, window, cx);
			} else {
				self.show_notice(
					format!("{} is trusted.", profile.active.folder.path()),
					false,
					cx,
				);
			}
			return;
		}
		let changed = if profile.trust == TrustState::Changed {
			"The commands changed since you trusted this folder.\n\n"
		} else {
			""
		};
		let lines = if profile.lines.is_empty() {
			"(nothing)".to_string()
		} else {
			profile
				.lines
				.iter()
				.map(|line| format!("- {line}"))
				.collect::<Vec<_>>()
				.join("\n")
		};
		let message = format!(
			"{changed}Trusting {} lets the {} profile run these commands there, including tools from its node_modules:\n\n{lines}\n\nTrust is stored outside the project and asked again when these commands change.",
			profile.active.folder.path(),
			profile.active.profile.name(),
		);
		let view = cx.entity().downgrade();
		let then = std::cell::RefCell::new(then);
		prompts::confirm(
			window,
			cx,
			"Trust this folder?",
			message,
			vec![
				("Cancel", Choice::Normal),
				("Trust Folder", Choice::Primary),
			],
			move |choice, window, cx| {
				if choice != 1 {
					return;
				}
				let then = then.borrow_mut().take();
				let profile = profile.clone();
				view.update(cx, |this, cx| {
					let print = trust::fingerprint(&profile.lines);
					if let Err(err) = this.tools.trust.trust(&profile.active.folder, &print) {
						this.show_notice(
							format!("Cannot save the trust setting: {err:#}"),
							true,
							cx,
						);
						return;
					}
					this.refresh_all_tools(window, cx);
					if let Some(then) = then {
						then(this, window, cx);
					}
				})
				.ok();
			},
		);
	}

	/// Runs a named command of the active file's profile in the folder that
	/// owns the profile, on the machine that holds the files.
	pub(super) fn run_profile_command(
		&mut self,
		name: &str,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(profile) = self.active_profile(cx).cloned() else {
			return;
		};
		let Some(command) = profile
			.active
			.profile
			.file
			.commands
			.iter()
			.find(|command| command.name == name)
			.cloned()
		else {
			return;
		};
		if !profile.trusted() {
			let name = name.to_string();
			self.prompt_trust(
				Some(Box::new(
					move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
						// The trust prompt refreshed the profile; run with it.
						let folder = profile.active.folder.clone();
						let print = trust::fingerprint(&profile.lines);
						if this.tools.trust.state(&folder, &print) == TrustState::Trusted {
							this.start_command(
								&name,
								&profile.active,
								&command.command,
								window,
								cx,
							);
						}
					},
				)),
				window,
				cx,
			);
			return;
		}
		self.start_command(name, &profile.active, &command.command, window, cx);
	}

	fn start_command(
		&mut self,
		name: &str,
		active: &Active,
		command: &[String],
		_window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(fs) = self.fs_for(active.folder.host()) else {
			self.show_notice("The host of this folder is not connected.", true, cx);
			return;
		};
		let Some((program, args)) = command.split_first() else {
			return;
		};
		let mut spec = CommandSpec::new(program.clone())
			.args(args.iter().cloned())
			.cwd(active.folder.path().to_string());
		spec.extra_path = vec![node_bin(&active.folder)];
		spec.env.push(("FORCE_COLOR".into(), "0".into()));
		let title = format!(
			"{} ({})",
			name,
			active.folder.file_name().unwrap_or(active.folder.path())
		);
		self.tools
			.output
			.update(cx, |output, cx| output.run(title, fs, spec, cx));
		self.tools.output_visible = true;
		self.search_visible = false;
		cx.notify();
	}

	pub(super) fn stop_command(&mut self, cx: &mut Context<Self>) {
		self.tools.output.update(cx, |output, cx| output.stop(cx));
	}

	/// Formats the active file: with the profile's formatter when the folder
	/// is trusted and it handles the language, else with a language server.
	pub(super) fn format_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(buffer) = self.active_buffer().cloned() else {
			return;
		};
		let (location, language, indentation, read_only) = {
			let buffer = buffer.read(cx);
			(
				buffer.location.clone(),
				buffer.language,
				buffer.indentation,
				buffer.read_only.is_some(),
			)
		};
		if read_only {
			return;
		}
		let formatter = self
			.active_profile(cx)
			.filter(|profile| profile.trusted())
			.and_then(|profile| {
				let formatter = profile.active.profile.file.formatter.clone()?;
				formatter
					.languages
					.iter()
					.any(|id| id == language.id)
					.then(|| (formatter, profile.active.clone()))
			});
		let text = buffer.read(cx).editor.read(cx).text().to_string();
		let version = buffer.read(cx).version.get();
		if let (Some((formatter, active)), Some(location)) = (formatter, location.clone())
			&& let Some(fs) = self.fs_for(location.host())
		{
			let command: Vec<String> = formatter
				.command
				.iter()
				.map(|arg| arg.replace("{file}", location.path()))
				.collect();
			let Some((program, args)) = command.split_first() else {
				return;
			};
			let mut spec = CommandSpec::new(program.clone())
				.args(args.iter().cloned())
				.cwd(active.folder.path().to_string());
			spec.extra_path = vec![node_bin(&active.folder)];
			let input = text.clone();
			cx.spawn_in(window, async move |this, cx| {
				let result =
					runtime::spawn(async move { run_formatter(fs, spec, input).await }).await;
				this.update_in(cx, |this, window, cx| match result {
					Ok(formatted) => replace_all(&buffer, version, &formatted, window, cx),
					Err(err) => {
						this.show_notice(format!("The formatter failed: {err:#}"), true, cx)
					}
				})
				.ok();
			})
			.detach();
			return;
		}
		let server = buffer.read(cx).tools.servers().into_iter().find(|server| {
			server
				.client()
				.is_some_and(|client| client.capabilities().document_formatting_provider.is_some())
		});
		let (Some(server), Some(location)) = (server, location) else {
			self.show_notice(
				"No formatter or language server formats this file.",
				false,
				cx,
			);
			return;
		};
		let rope = buffer.read(cx).editor.read(cx).text().clone();
		buffer.read(cx).tools.sync(&rope);
		cx.spawn_in(window, async move |this, cx| {
			let result = runtime::spawn(async move {
				let client = server
					.ready()
					.await
					.ok_or_else(|| anyhow::anyhow!("the language server is not running"))?;
				let params = lsp_types::DocumentFormattingParams {
					text_document: lsp_types::TextDocumentIdentifier {
						uri: lsp::to_uri(&location)?,
					},
					options: lsp_types::FormattingOptions {
						tab_size: indentation.width as u32,
						insert_spaces: !indentation.hard_tabs,
						..Default::default()
					},
					work_done_progress_params: Default::default(),
				};
				let edits = client
					.request::<lsp_types::request::Formatting>(params, None)
					.await?
					.unwrap_or_default();
				Ok((edits, client.encoding()))
			})
			.await;
			this.update_in(cx, |this, window, cx| match result {
				Ok((edits, encoding)) => {
					apply_edits(&buffer, version, &text, edits, encoding, window, cx)
				}
				Err(err) => this.show_notice(format!("Formatting failed: {err:#}"), true, cx),
			})
			.ok();
		})
		.detach();
	}

	/// Opens a definition in another file and selects it. Positions from the
	/// server count UTF-16 units; they are converted once the file is open.
	pub(super) fn show_definition(
		&mut self,
		location: Location,
		range: lsp_types::Range,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.open_location_then(location, window, cx, move |this, buffer, window, cx| {
			this.reveal_editor(false, window, cx);
			let editor = buffer.read(cx).editor.clone();
			editor.update(cx, |state, cx| {
				let text = state.text().to_string();
				let index = LineIndex::new(&text);
				let start = index.to_chars(range.start, Encoding::Utf16);
				state.set_cursor_position(start, window, cx);
			});
		});
	}

	/// Stops servers and the running command, when the window closes.
	pub(super) fn stop_tools(&mut self, cx: &mut Context<Self>) {
		self.tools.output.update(cx, |output, cx| output.stop(cx));
		let manager = self.tools.manager.clone();
		// Block briefly: child processes must not outlive the editor.
		let _ = runtime::handle().block_on(async move {
			tokio::time::timeout(Duration::from_secs(5), manager.shutdown_all()).await
		});
	}

	/// The show document handler of a buffer's editor: definitions in other
	/// files open in their own tab.
	pub(super) fn install_show_document(&self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
		let view = cx.entity().downgrade();
		let (editor, host) = {
			let buffer = buffer.read(cx);
			(
				buffer.editor.clone(),
				buffer
					.location
					.as_ref()
					.map(|location| location.host().clone()),
			)
		};
		let own = buffer.downgrade();
		editor.update(cx, |state, _| {
			state.lsp_mut().show_document = Some(std::rc::Rc::new(move |params, window, cx| {
				let host = host.clone().unwrap_or(Host::Local);
				let Some(target) = lsp::from_uri(&params.uri, &host) else {
					return false;
				};
				let same = own
					.upgrade()
					.and_then(|buffer| buffer.read(cx).location.clone())
					.is_some_and(|location| lsp::same_file(&location, &target));
				if same {
					return false;
				}
				let range = params.selection.unwrap_or_default();
				view.update(cx, |this, cx| {
					this.show_definition(target, range, window, cx)
				})
				.is_ok()
			}));
		});
	}
}

async fn run_formatter(
	fs: Arc<dyn FileSystem>,
	spec: CommandSpec,
	input: String,
) -> anyhow::Result<String> {
	let mut process = fs.spawn(spec).await?;
	let mut stdin = process
		.stdin
		.take()
		.ok_or_else(|| anyhow::anyhow!("no stdin"))?;
	let mut stdout = process
		.stdout
		.take()
		.ok_or_else(|| anyhow::anyhow!("no stdout"))?;
	let mut stderr = process.stderr.take();
	let writer = tokio::spawn(async move {
		let _ = stdin.write_all(input.as_bytes()).await;
		let _ = stdin.shutdown().await;
	});
	let mut output = Vec::new();
	let mut errors = Vec::new();
	let read = async {
		stdout.read_to_end(&mut output).await?;
		if let Some(stderr) = stderr.as_mut() {
			stderr.read_to_end(&mut errors).await?;
		}
		anyhow::Ok(())
	};
	tokio::time::timeout(Duration::from_secs(30), read)
		.await
		.map_err(|_| anyhow::anyhow!("the formatter took too long"))??;
	let _ = writer.await;
	let code = process.control.wait().await?;
	if code != Some(0) {
		let message = String::from_utf8_lossy(&errors);
		anyhow::bail!(
			"{}",
			message.lines().next().unwrap_or("it exited with an error")
		);
	}
	String::from_utf8(output).map_err(|_| anyhow::anyhow!("the formatter wrote invalid UTF-8"))
}

/// Replaces the whole text in one undoable edit, unless the buffer changed
/// since the formatter started.
fn replace_all(
	buffer: &Entity<Buffer>,
	version: u64,
	formatted: &str,
	window: &mut Window,
	cx: &mut gpui_kit::App,
) {
	if buffer.read(cx).version.get() != version {
		return;
	}
	let editor = buffer.read(cx).editor.clone();
	editor.update(cx, |state, cx| {
		if *state.text() == *formatted {
			return;
		}
		let end = state.text().offset_to_position(state.text().len());
		let edit = lsp_types::TextEdit {
			range: lsp_types::Range::new(lsp_types::Position::new(0, 0), end),
			new_text: formatted.to_string(),
		};
		let position = state.cursor_position();
		state.apply_lsp_edits(&vec![edit], window, cx);
		state.set_cursor_position(position, window, cx);
	});
}

/// Applies a server's edits (all relative to `text`), last first so earlier
/// positions stay valid.
fn apply_edits(
	buffer: &Entity<Buffer>,
	version: u64,
	text: &str,
	mut edits: Vec<lsp_types::TextEdit>,
	encoding: Encoding,
	window: &mut Window,
	cx: &mut gpui_kit::App,
) {
	if edits.is_empty() || buffer.read(cx).version.get() != version {
		return;
	}
	let index = LineIndex::new(text);
	edits
		.sort_by_key(|edit| std::cmp::Reverse((edit.range.start.line, edit.range.start.character)));
	let converted: Vec<_> = edits
		.into_iter()
		.map(|edit| lsp_types::TextEdit {
			range: lsp_types::Range::new(
				index.to_chars(edit.range.start, encoding),
				index.to_chars(edit.range.end, encoding),
			),
			new_text: edit.new_text,
		})
		.collect();
	let editor = buffer.read(cx).editor.clone();
	editor.update(cx, |state, cx| {
		state.apply_lsp_edits(&converted, window, cx)
	});
}
