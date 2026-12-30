//! The window's root view: sidebar, tabs, editor, panels and status bar.
mod language;
mod previews;
mod ssh;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Editor, Position, Redo, Replace, RopeExt as _, Search, Undo};
use gpui_kit::component::menu::AppMenuBar;
use gpui_kit::component::{
	ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
	App, AppContext as _, Context, ElementId, Entity, ExternalPaths, FocusHandle, Focusable,
	InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, PathPromptOptions,
	Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
	div, prelude::FluentBuilder as _, px,
};
use rubric_core::config::{self, Config, ConfigError};
use rubric_core::document::{self, DiskChange, Opened, SaveResult};
use rubric_core::fs::{FileSystem, LocalFs};
use rubric_core::location::{Host, Location};
use rubric_core::ssh::ConnectionState;
use rubric_core::text::{Encoding, LineEnding, TextFormat};
use rubric_core::{APP_NAME, comment, recovery, runtime};

use crate::actions::*;
use crate::buffer::{Buffer, BufferEvent, BufferInit};
use crate::file_tree::{FileTree, TreeEvent};
use crate::find_bar::{FindBar, FindBarEvent};
use crate::picker::{Pick, Picker};
use crate::preview::Mode;
use crate::project_search::{ProjectSearch, ProjectSearchEvent};
use crate::prompts::{self, Choice};
use crate::remote::{self, UiPrompter};

/// Called when a save finishes, with whether it saved.
type AfterSave = Box<dyn FnOnce(&mut Workspace, bool, &mut Window, &mut Context<Workspace>)>;

const SIDEBAR_WIDTH: f32 = 260.;
const SEARCH_PANEL_HEIGHT: f32 = 280.;
const NOTICE_TIME: Duration = Duration::from_secs(10);

/// What to open at start.
#[derive(Clone, Debug, Default)]
pub struct Startup {
	pub path: Option<PathBuf>,
	/// The config folder: user profiles and trusted folders live here.
	/// `None` keeps trust in memory and reads no user profiles (tests).
	pub data_dir: Option<PathBuf>,
}

pub struct Workspace {
	focus: FocusHandle,
	pub config: Rc<Config>,
	config_error: Option<ConfigError>,
	local_fs: Arc<dyn FileSystem>,
	tree: Entity<FileTree>,
	buffers: Vec<Entity<Buffer>>,
	active: Option<usize>,
	find_bar: Entity<FindBar>,
	find_visible: bool,
	search: Entity<ProjectSearch>,
	search_visible: bool,
	sidebar_visible: bool,
	recovery: Option<Arc<recovery::Session>>,
	notice: Option<(SharedString, bool)>,
	notice_task: Option<Task<()>>,
	file_list: Option<(Location, Rc<Vec<String>>)>,
	next_id: u64,
	untitled_count: u64,
	menu_bar: Entity<AppMenuBar>,
	closing: bool,
	buffer_subscriptions: HashMap<u64, Subscription>,
	/// Connected SSH hosts, by the name the user typed.
	remote: HashMap<String, ssh::RemoteHost>,
	prompter: Arc<UiPrompter>,
	/// A host being connected to, for the status bar.
	connecting: Option<String>,
	/// Profiles, trust, language servers and the output panel.
	tools: language::Tools,
	previews: previews::Previews,
	_subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
	fn focus_handle(&self, _: &App) -> FocusHandle {
		self.focus.clone()
	}
}

impl Workspace {
	pub fn new(
		startup: Startup,
		loaded: config::Loaded,
		recovery_root: Option<PathBuf>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		let tree = cx.new(FileTree::new);
		let find_bar = cx.new(|cx| FindBar::new(window, cx));
		let search = cx.new(|cx| ProjectSearch::new(window, cx));
		let menu_bar = AppMenuBar::new(cx);
		let subscriptions = vec![
			cx.subscribe_in(&tree, window, Self::on_tree_event),
			cx.subscribe_in(
				&find_bar,
				window,
				|this, _, event, window, cx| match event {
					FindBarEvent::Close => this.close_find_bar(window, cx),
				},
			),
			cx.subscribe_in(&search, window, Self::on_search_event),
			cx.observe_window_activation(window, |this, window, cx| {
				if window.is_window_active() {
					this.check_disk_changes(window, cx);
					this.check_preview_images(cx);
				}
			}),
		];

		// Unsaved work from an instance that ended without closing cleanly.
		let orphans = recovery_root
			.as_deref()
			.map(recovery::find_orphans)
			.unwrap_or_default();
		let recovery = recovery_root.as_deref().and_then(|root| {
			recovery::Session::start(root)
				.map_err(|err| log::warn!("no recovery folder: {err:#}"))
				.ok()
				.map(Arc::new)
		});

		// Questions from SSH connections are shown here, one at a time.
		let (prompter, mut jobs) = UiPrompter::new();
		cx.spawn_in(window, async move |this, cx| {
			while let Some(job) = jobs.recv().await {
				let shown = this.update_in(cx, |_, window, cx| remote::show(job, window, cx));
				if shown.is_err() {
					break;
				}
			}
		})
		.detach();

		let (tools, lsp_events) = language::Tools::new(startup.data_dir.clone(), window, cx);

		let focus = cx.focus_handle();
		// Key bindings need a focused element in the window.
		focus.focus(window, cx);
		let mut this = Self {
			focus,
			config: Rc::new(loaded.config),
			config_error: loaded.error,
			local_fs: Arc::new(LocalFs::new()),
			tree,
			buffers: Vec::new(),
			active: None,
			find_bar,
			find_visible: false,
			search,
			search_visible: false,
			sidebar_visible: true,
			recovery,
			notice: None,
			notice_task: None,
			file_list: None,
			next_id: 1,
			untitled_count: 0,
			menu_bar,
			closing: false,
			buffer_subscriptions: HashMap::new(),
			remote: HashMap::new(),
			prompter: Arc::new(prompter),
			connecting: None,
			tools,
			previews: previews::Previews::new(cx),
			_subscriptions: subscriptions,
		};
		this.start_tools(lsp_events, window, cx);
		this.configure_ai(cx);
		this.sidebar_visible = this.config.editor.show_sidebar;
		if let Some(path) = startup.path {
			this.open_path(path, window, cx);
		}
		if !orphans.is_empty() {
			let view = cx.entity().downgrade();
			window.defer(cx, move |window, cx| {
				view.update(cx, |this, cx| this.offer_recovery(orphans, window, cx))
					.ok();
			});
		}
		this.update_title(window, cx);
		this
	}

	// ----- read access, used by tests -----

	pub fn buffers(&self) -> &[Entity<Buffer>] {
		&self.buffers
	}

	pub fn active(&self) -> Option<&Entity<Buffer>> {
		self.active_buffer()
	}

	pub fn notice(&self) -> Option<&str> {
		self.notice.as_ref().map(|(text, _)| text.as_ref())
	}

	pub fn config_error(&self) -> Option<&ConfigError> {
		self.config_error.as_ref()
	}

	pub fn find_bar(&self) -> &Entity<FindBar> {
		&self.find_bar
	}

	pub fn tree(&self) -> &Entity<FileTree> {
		&self.tree
	}

	pub fn project_search(&self) -> &Entity<ProjectSearch> {
		&self.search
	}

	pub fn sidebar_visible(&self) -> bool {
		self.sidebar_visible
	}

	// ----- hosts and folders -----

	fn fs_for(&self, host: &Host) -> Option<Arc<dyn FileSystem>> {
		match host {
			Host::Local => Some(self.local_fs.clone()),
			Host::Ssh(label) => self.remote.get(label).map(|remote| remote.fs.clone()),
		}
	}

	pub fn root(&self, cx: &App) -> Option<Location> {
		self.tree.read(cx).root().cloned()
	}

	fn set_root(&mut self, root: Option<Location>, window: &mut Window, cx: &mut Context<Self>) {
		let fs = root.as_ref().and_then(|root| self.fs_for(root.host()));
		self.tree
			.update(cx, |tree, cx| tree.set_root(root.clone(), fs.clone(), cx));
		self.search
			.update(cx, |search, _| search.set_root(root.clone(), fs));
		self.file_list = None;
		if root.is_some() {
			self.sidebar_visible = true;
		}
		self.update_title(window, cx);
		self.reload_profiles(window, cx);
		cx.notify();
	}

	/// Opens a local path given on the command line or dropped on the window.
	pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
		let path = std::path::absolute(&path).unwrap_or(path);
		if path.is_dir() {
			self.set_root(Some(Location::local(&path)), window, cx);
		} else if path.exists() {
			self.open_location(Location::local(&path), window, cx);
		} else if path.parent().is_some_and(|parent| parent.is_dir()) {
			// A new file: saving creates it.
			self.add_buffer(
				BufferInit {
					id: 0,
					location: Some(Location::local(&path)),
					untitled: String::new(),
					text: String::new(),
					format: TextFormat::default(),
					read_only: None,
					disk: None,
					restored: false,
				},
				window,
				cx,
			);
		} else {
			self.show_notice(format!("{} does not exist.", path.display()), true, cx);
		}
	}

	fn update_title(&self, window: &mut Window, cx: &App) {
		let mut parts = Vec::new();
		if let Some(buffer) = self.active_buffer() {
			let buffer = buffer.read(cx);
			let dirty = if buffer.is_dirty() { "\u{25cf} " } else { "" };
			parts.push(format!("{dirty}{}", buffer.title()));
		}
		if let Some(root) = self.tree.read(cx).root() {
			parts.push(root.file_name().unwrap_or(root.path()).to_string());
		}
		parts.push(APP_NAME.to_string());
		window.set_window_title(&parts.join(" - "));
	}

	fn show_notice(&mut self, text: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
		let text: SharedString = text.into();
		if error {
			log::warn!("{text}");
		}
		self.notice = Some((text, error));
		self.notice_task = Some(cx.spawn(async move |this, cx| {
			cx.background_executor().timer(NOTICE_TIME).await;
			this.update(cx, |this, cx| {
				this.notice = None;
				cx.notify();
			})
			.ok();
		}));
		cx.notify();
	}

	// ----- buffers -----

	fn active_buffer(&self) -> Option<&Entity<Buffer>> {
		self.active.and_then(|index| self.buffers.get(index))
	}

	fn find_buffer(&self, location: &Location, cx: &App) -> Option<usize> {
		self.buffers
			.iter()
			.position(|buffer| buffer.read(cx).location.as_ref() == Some(location))
	}

	fn add_buffer(
		&mut self,
		mut init: BufferInit,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Entity<Buffer> {
		init.id = self.next_id;
		self.next_id += 1;
		if init.location.is_none() && init.untitled.is_empty() {
			self.untitled_count += 1;
			init.untitled = format!("Untitled-{}", self.untitled_count);
		}
		let settings = self.config.editor.clone();
		let recovery = self.recovery.clone();
		let buffer = cx.new(|cx| Buffer::new(init, &settings, recovery, window, cx));
		let id = buffer.read(cx).id;
		let subscription = cx.subscribe_in(&buffer, window, |this, _, event, window, cx| {
			match event {
				BufferEvent::Edited => this.update_title(window, cx),
				BufferEvent::CursorMoved => {}
			}
			cx.notify();
		});
		self.buffer_subscriptions.insert(id, subscription);
		self.install_show_document(&buffer, cx);
		self.refresh_tools(buffer.clone(), window, cx);
		let index = match self.active {
			Some(active) => active + 1,
			None => self.buffers.len(),
		};
		self.buffers.insert(index, buffer.clone());
		self.activate(index, window, cx);
		self.preview_on_open(&buffer, window, cx);
		buffer
	}

	fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
		let Some(buffer) = self.buffers.get(index).cloned() else {
			return;
		};
		self.active = Some(index);
		let editor = buffer.read(cx).editor.clone();
		if self.find_visible {
			self.find_bar
				.update(cx, |bar, cx| bar.set_target(Some(editor.clone()), cx));
		}
		let location = buffer.read(cx).location.clone();
		self.tree
			.update(cx, |tree, cx| tree.select(location.as_ref(), cx));
		self.focus_editor(window, cx);
		self.update_title(window, cx);
		cx.notify();
	}

	/// Opens a file, or switches to its tab when it is open.
	pub fn open_location(
		&mut self,
		location: Location,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.open_location_then(location, window, cx, |_, _, _, _| {});
	}

	fn open_location_then(
		&mut self,
		location: Location,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, Entity<Buffer>, &mut Window, &mut Context<Self>) + 'static,
	) {
		if let Some(index) = self.find_buffer(&location, cx) {
			self.activate(index, window, cx);
			let buffer = self.buffers[index].clone();
			then(self, buffer, window, cx);
			return;
		}
		let Some(fs) = self.fs_for(location.host()) else {
			self.show_notice(format!("{} is not connected.", location.host()), true, cx);
			return;
		};
		cx.spawn_in(window, async move |this, cx| {
			let result = runtime::spawn({
				let path = location.path().to_string();
				async move { document::open(fs, path).await }
			})
			.await;
			this.update_in(cx, |this, window, cx| {
				let opened = match result {
					Ok(Opened::Text(opened)) => opened,
					Ok(Opened::Binary) => {
						this.show_notice(
							format!("{} is a binary file and was not opened.", location),
							true,
							cx,
						);
						return;
					}
					Ok(Opened::TooLarge(len)) => {
						this.show_notice(
							format!(
								"{} is too large to open ({} MB).",
								location,
								len / (1024 * 1024)
							),
							true,
							cx,
						);
						return;
					}
					Err(err) => {
						this.show_notice(format!("Cannot open {location}: {err:#}"), true, cx);
						return;
					}
				};
				// It may have been opened while this one was loading.
				if let Some(index) = this.find_buffer(&location, cx) {
					this.activate(index, window, cx);
					let buffer = this.buffers[index].clone();
					then(this, buffer, window, cx);
					return;
				}
				let read_only = opened.read_only.clone();
				let buffer = this.add_buffer(
					BufferInit {
						id: 0,
						location: Some(location.clone()),
						untitled: String::new(),
						text: opened.text,
						format: opened.format,
						read_only: opened.read_only,
						disk: Some(opened.disk),
						restored: false,
					},
					window,
					cx,
				);
				if let Some(reason) = read_only {
					this.show_notice(format!("Opened read-only: {reason}"), false, cx);
				}
				then(this, buffer, window, cx);
			})
			.ok();
		})
		.detach();
	}

	fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.add_buffer(
			BufferInit {
				id: 0,
				location: None,
				untitled: String::new(),
				text: String::new(),
				format: TextFormat {
					encoding: Encoding::Utf8,
					line_ending: LineEnding::native(),
					mixed_line_endings: false,
				},
				read_only: None,
				disk: None,
				restored: false,
			},
			window,
			cx,
		);
	}

	fn close_buffer_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
		if index >= self.buffers.len() {
			return;
		}
		let buffer = self.buffers.remove(index);
		let id = buffer.update(cx, |buffer, _| {
			buffer.forget_recovery();
			buffer.id
		});
		self.buffer_subscriptions.remove(&id);
		self.tools.buffers.remove(&id);
		self.previews.close(id);
		if self.buffers.is_empty() {
			self.active = None;
			self.find_bar.update(cx, |bar, cx| bar.set_target(None, cx));
			self.focus.focus(window, cx);
		} else {
			let next = match self.active {
				Some(active) if active > index => active - 1,
				Some(active) if active == index => index.min(self.buffers.len() - 1),
				Some(active) => active,
				None => 0,
			};
			self.activate(next, window, cx);
		}
		self.update_title(window, cx);
		cx.notify();
	}

	fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
		let Some(buffer) = self.buffers.get(index).cloned() else {
			return;
		};
		if !buffer.read(cx).is_dirty() {
			self.close_buffer_now(index, window, cx);
			return;
		}
		let title = buffer.read(cx).title();
		let view = cx.entity().downgrade();
		prompts::confirm(
			window,
			cx,
			"Unsaved changes",
			format!("Save the changes to {title} before closing?"),
			vec![
				("Cancel", Choice::Normal),
				("Don't Save", Choice::Danger),
				("Save", Choice::Primary),
			],
			move |choice, window, cx| {
				let buffer = buffer.clone();
				view.update(cx, |this, cx| {
					let Some(index) = this
						.buffers
						.iter()
						.position(|other| other.entity_id() == buffer.entity_id())
					else {
						return;
					};
					match choice {
						1 => this.close_buffer_now(index, window, cx),
						2 => {
							this.save_buffer(
								buffer.clone(),
								false,
								window,
								cx,
								move |this, saved, window, cx| {
									if saved
										&& let Some(index) = this.buffers.iter().position(|other| {
											other.entity_id() == buffer.entity_id()
										}) {
										this.close_buffer_now(index, window, cx);
									}
								},
							)
						}
						_ => {}
					}
				})
				.ok();
			},
		);
	}

	// ----- saving -----

	/// Saves a buffer and calls `then` with whether it was saved.
	fn save_buffer(
		&mut self,
		buffer: Entity<Buffer>,
		force: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
	) {
		let (location, read_only, format, disk, text) = {
			let buffer = buffer.read(cx);
			(
				buffer.location.clone(),
				buffer.read_only.clone(),
				buffer.format.clone(),
				buffer.disk.clone(),
				buffer.text(cx),
			)
		};
		let Some(location) = location else {
			self.save_as(buffer, window, cx, then);
			return;
		};
		if let Some(reason) = read_only {
			self.show_notice(format!("Cannot save: {reason}"), true, cx);
			then(self, false, window, cx);
			return;
		}
		let Some(fs) = self.fs_for(location.host()) else {
			self.show_notice(
				format!("Cannot save: {} is not connected.", location.host()),
				true,
				cx,
			);
			then(self, false, window, cx);
			return;
		};
		let known = if force { None } else { disk };
		cx.spawn_in(window, async move |this, cx| {
			let result = runtime::spawn({
				let path = location.path().to_string();
				async move { document::save(fs, path, text, format, known).await }
			})
			.await;
			this.update_in(cx, |this, window, cx| match result {
				Ok(SaveResult::Saved { disk, in_place }) => {
					buffer.update(cx, |buffer, cx| buffer.mark_saved(Some(disk), cx));
					if in_place {
						log::info!("{location} was written in place");
					}
					this.after_save(&location, window, cx);
					then(this, true, window, cx);
				}
				Ok(SaveResult::Conflict(change)) => {
					this.resolve_conflict(buffer.clone(), change, window, cx, then);
				}
				Err(err) => {
					this.show_notice(format!("Could not save {location}: {err:#}"), true, cx);
					then(this, false, window, cx);
				}
			})
			.ok();
		})
		.detach();
	}

	fn resolve_conflict(
		&mut self,
		buffer: Entity<Buffer>,
		change: DiskChange,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
	) {
		let title = buffer.read(cx).title();
		let message = match change {
			DiskChange::Deleted => format!("{title} was deleted on disk since it was opened."),
			_ => format!("{title} changed on disk since it was opened."),
		};
		let view = cx.entity().downgrade();
		let then = std::cell::RefCell::new(Some(then));
		let reload = change != DiskChange::Deleted;
		let mut buttons = vec![("Cancel", Choice::Normal)];
		if reload {
			buttons.push(("Reload from Disk", Choice::Normal));
		}
		buttons.push(("Overwrite", Choice::Danger));
		prompts::confirm(
			window,
			cx,
			"File changed on disk",
			message,
			buttons,
			move |choice, window, cx| {
				let Some(then) = then.borrow_mut().take() else {
					return;
				};
				let buffer = buffer.clone();
				view.update(cx, |this, cx| {
					let overwrite = choice == if reload { 2 } else { 1 };
					if overwrite {
						this.save_buffer(buffer, true, window, cx, then);
					} else if reload && choice == 1 {
						this.reload_buffer(buffer, window, cx);
						then(this, false, window, cx);
					} else {
						then(this, false, window, cx);
					}
				})
				.ok();
			},
		);
	}

	fn reload_buffer(
		&mut self,
		buffer: Entity<Buffer>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(location) = buffer.read(cx).location.clone() else {
			return;
		};
		let Some(fs) = self.fs_for(location.host()) else {
			return;
		};
		cx.spawn_in(window, async move |this, cx| {
			let result = runtime::spawn({
				let path = location.path().to_string();
				async move { document::open(fs, path).await }
			})
			.await;
			this.update_in(cx, |this, window, cx| match result {
				Ok(Opened::Text(opened)) => {
					buffer.update(cx, |buffer, cx| {
						buffer.reload(
							opened.text,
							opened.format,
							opened.read_only,
							opened.disk,
							window,
							cx,
						)
					});
					// Reloading focuses the editor, which a preview may hide.
					this.focus_preview(window, cx);
				}
				Ok(_) => {
					this.show_notice(format!("{location} is no longer a text file."), true, cx)
				}
				Err(err) => {
					this.show_notice(format!("Cannot reload {location}: {err:#}"), true, cx)
				}
			})
			.ok();
		})
		.detach();
	}

	fn save_as(
		&mut self,
		buffer: Entity<Buffer>,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
	) {
		let current = buffer.read(cx).location.clone();
		let host = current
			.as_ref()
			.map(|location| location.host().clone())
			.or_else(|| self.root(cx).map(|root| root.host().clone()))
			.unwrap_or(Host::Local);
		if !host.is_local() {
			// Remote files: ask for a path on that host.
			let initial = current
				.as_ref()
				.map(|location| location.path().to_string())
				.or_else(|| self.root(cx).map(|root| root.path().to_string()))
				.unwrap_or_default();
			let view = cx.entity().downgrade();
			let then = std::cell::RefCell::new(Some(then));
			prompts::prompt_text(
				window,
				cx,
				"Save As",
				&initial,
				None,
				move |path, window, cx| {
					if path.trim().is_empty() {
						return Err("Enter a path.".into());
					}
					let Some(then) = then.borrow_mut().take() else {
						return Ok(());
					};
					let location = Location::new(host.clone(), path.trim().to_string());
					let buffer = buffer.clone();
					view.update(cx, |this, cx| {
						this.save_to(buffer, location, window, cx, then)
					})
					.ok();
					Ok(())
				},
			);
			return;
		}
		let directory = current
			.as_ref()
			.and_then(|location| location.parent())
			.or_else(|| self.root(cx))
			.map(|location| PathBuf::from(location.path()))
			.or_else(dirs_home)
			.unwrap_or_else(|| PathBuf::from("."));
		let name = buffer.read(cx).title();
		let receiver = cx.prompt_for_new_path(&directory, Some(&name));
		cx.spawn_in(window, async move |this, cx| {
			let picked = receiver.await.ok().and_then(Result::ok).flatten();
			this.update_in(cx, |this, window, cx| match picked {
				Some(path) => this.save_to(buffer, Location::local(&path), window, cx, then),
				None => then(this, false, window, cx),
			})
			.ok();
		})
		.detach();
	}

	fn save_to(
		&mut self,
		buffer: Entity<Buffer>,
		location: Location,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
	) {
		buffer.update(cx, |buffer, cx| {
			buffer.disk = None;
			buffer.read_only = None;
			if !buffer.format.encoding.is_writable() {
				buffer.format.encoding = Encoding::Utf8;
			}
			buffer.set_location(location, cx);
		});
		self.save_buffer(buffer, true, window, cx, then);
	}

	fn after_save(&mut self, location: &Location, window: &mut Window, cx: &mut Context<Self>) {
		// Files that decide profiles: detect again.
		let name = location.file_name().unwrap_or_default();
		let in_profiles = location
			.parent()
			.and_then(|parent| {
				parent
					.file_name()
					.map(|dir| dir == rubric_core::profile::PROJECT_DIR)
			})
			.unwrap_or(false);
		if in_profiles
			|| matches!(
				name,
				"package.json"
					| "angular.json"
					| "svelte.config.js"
					| "svelte.config.ts"
					| ".gitignore"
			) {
			self.reload_profiles(window, cx);
		} else if let Some(buffer) = self
			.find_buffer(location, cx)
			.and_then(|index| self.buffers.get(index).cloned())
		{
			// Save As can change the file's language.
			self.refresh_tools(buffer, window, cx);
		}
		if location.host().is_local()
			&& config::config_path()
				.is_some_and(|path| path.as_path() == Path::new(location.path()))
		{
			self.reload_config(window, cx);
		}
		if let Some(parent) = location.parent() {
			let tree_root = self.tree.read(cx).root().cloned();
			if tree_root.is_some_and(|root| parent.starts_with(&root)) {
				self.tree.update(cx, |tree, cx| tree.refresh(cx));
				self.file_list = None;
			}
		}
		self.update_title(window, cx);
	}

	fn save_all(
		&mut self,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
	) {
		let dirty: Vec<Entity<Buffer>> = self
			.buffers
			.iter()
			.filter(|buffer| buffer.read(cx).is_dirty())
			.cloned()
			.collect();
		self.save_each(dirty, true, window, cx, Box::new(then));
	}

	fn save_each(
		&mut self,
		mut rest: Vec<Entity<Buffer>>,
		all_saved: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
		then: AfterSave,
	) {
		if rest.is_empty() {
			then(self, all_saved, window, cx);
			return;
		}
		let buffer = rest.remove(0);
		if let Some(index) = self
			.buffers
			.iter()
			.position(|other| other.entity_id() == buffer.entity_id())
		{
			self.activate(index, window, cx);
		}
		self.save_buffer(buffer, false, window, cx, move |this, saved, window, cx| {
			this.save_each(rest, all_saved && saved, window, cx, then);
		});
	}

	// ----- closing -----

	/// Whether the window may close now. With unsaved work it asks first and
	/// closes the window itself when the user decides.
	pub fn can_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
		if self.closing {
			return true;
		}
		let dirty: Vec<String> = self
			.buffers
			.iter()
			.filter(|buffer| buffer.read(cx).is_dirty())
			.map(|buffer| buffer.read(cx).title())
			.collect();
		if dirty.is_empty() {
			self.finish(cx);
			return true;
		}
		if window.has_active_dialog(cx) {
			return false;
		}
		let message = if dirty.len() == 1 {
			format!("{} has unsaved changes.", dirty[0])
		} else {
			format!(
				"{} files have unsaved changes: {}.",
				dirty.len(),
				dirty.join(", ")
			)
		};
		let view = cx.entity().downgrade();
		prompts::confirm(
			window,
			cx,
			"Unsaved changes",
			message,
			vec![
				("Cancel", Choice::Normal),
				("Don't Save", Choice::Danger),
				("Save All", Choice::Primary),
			],
			move |choice, window, cx| {
				view.update(cx, |this, cx| match choice {
					1 => {
						for buffer in &this.buffers {
							buffer.update(cx, |buffer, _| buffer.forget_recovery());
						}
						this.close_window(window, cx);
					}
					2 => this.save_all(window, cx, |this, saved, window, cx| {
						if saved {
							this.close_window(window, cx);
						}
					}),
					_ => {}
				})
				.ok();
			},
		);
		false
	}

	fn finish(&mut self, cx: &mut Context<Self>) {
		self.closing = true;
		self.stop_tools(cx);
		self.close_connections();
		if let Some(session) = &self.recovery {
			session.clear();
		}
	}

	fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.finish(cx);
		window.remove_window();
	}

	// ----- disk changes -----

	/// Reloads clean buffers whose file changed on disk.
	fn check_disk_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		for buffer in self.buffers.clone() {
			let (location, disk, dirty) = {
				let buffer = buffer.read(cx);
				(
					buffer.location.clone(),
					buffer.disk.clone(),
					buffer.is_dirty(),
				)
			};
			let (Some(location), Some(disk)) = (location, disk) else {
				continue;
			};
			if dirty {
				continue;
			}
			let Some(fs) = self.fs_for(location.host()) else {
				continue;
			};
			cx.spawn_in(window, async move |this, cx| {
				let change = runtime::spawn({
					let (fs, path) = (fs.clone(), location.path().to_string());
					async move { document::check(fs, path, disk).await }
				})
				.await;
				if let Ok(DiskChange::Modified) = change {
					this.update_in(cx, |this, window, cx| {
						if !buffer.read(cx).is_dirty() {
							this.reload_buffer(buffer, window, cx);
						}
					})
					.ok();
				}
			})
			.detach();
		}
	}

	// ----- recovery -----

	fn offer_recovery(
		&mut self,
		mut orphans: Vec<recovery::Orphan>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		// A file can be in more than one ended session: keep the newest copy.
		// Session folder names start with their start time.
		orphans.sort_by(|a, b| a.dir.cmp(&b.dir));
		let mut entries: Vec<recovery::Entry> = Vec::new();
		for entry in orphans.iter().flat_map(|orphan| orphan.entries.iter()) {
			if let Some(location) = entry.location() {
				entries.retain(|kept| kept.location().as_ref() != Some(&location));
			}
			entries.push(entry.clone());
		}
		let names: Vec<String> = entries
			.iter()
			.map(|entry| {
				entry
					.location()
					.map(|location| location.to_string())
					.unwrap_or_else(|| entry.title.clone())
			})
			.collect();
		let message = format!(
			"{APP_NAME} did not close cleanly last time. Unsaved changes were kept for: {}.",
			names.join(", ")
		);
		let orphans = std::cell::RefCell::new(Some(orphans));
		let view = cx.entity().downgrade();
		prompts::confirm(
			window,
			cx,
			"Restore unsaved changes?",
			message,
			vec![("Restore", Choice::Primary), ("Discard", Choice::Danger)],
			move |choice, window, cx| {
				let Some(orphans) = orphans.borrow_mut().take() else {
					return;
				};
				if choice == 0 {
					view.update(cx, |this, cx| {
						for entry in &entries {
							this.restore(entry.clone(), window, cx);
						}
					})
					.ok();
				}
				for orphan in orphans {
					if let Err(err) = orphan.discard() {
						log::warn!("could not remove a recovery folder: {err:#}");
					}
				}
			},
		);
	}

	fn restore(&mut self, entry: recovery::Entry, window: &mut Window, cx: &mut Context<Self>) {
		let Some(location) = entry.location() else {
			self.add_buffer(
				BufferInit {
					id: 0,
					location: None,
					untitled: entry.title.clone(),
					text: entry.text,
					format: TextFormat::default(),
					read_only: None,
					disk: None,
					restored: true,
				},
				window,
				cx,
			);
			return;
		};
		let text = entry.text;
		let fallback = location.clone();
		let restored_text = text.clone();
		if self.fs_for(location.host()).is_none() {
			// Not connected: keep the text in a buffer that knows its path.
			self.add_buffer(
				BufferInit {
					id: 0,
					location: Some(fallback),
					untitled: String::new(),
					text,
					format: TextFormat::default(),
					read_only: None,
					disk: None,
					restored: true,
				},
				window,
				cx,
			);
			return;
		}
		self.open_location_then(location, window, cx, move |_, buffer, window, cx| {
			buffer.update(cx, |buffer, cx| {
				buffer.editor.update(cx, |state, cx| {
					state.replace_all(restored_text, window, cx);
				});
			});
		});
	}

	// ----- config -----

	fn open_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(path) = config::config_path() else {
			self.show_notice("This system has no config folder.", true, cx);
			return;
		};
		if !path.exists() {
			let created = path
				.parent()
				.map(std::fs::create_dir_all)
				.transpose()
				.and_then(|_| std::fs::write(&path, config::TEMPLATE));
			if let Err(err) = created {
				self.show_notice(format!("Cannot create {}: {err}", path.display()), true, cx);
				return;
			}
		}
		let line = self.config_error.as_ref().and_then(|error| error.line);
		self.open_location_then(
			Location::local(&path),
			window,
			cx,
			move |_, buffer, window, cx| {
				if let Some(line) = line {
					buffer.update(cx, |buffer, cx| {
						buffer.editor.update(cx, |state, cx| {
							state.set_cursor_position(
								Position::new(line.saturating_sub(1) as u32, 0),
								window,
								cx,
							);
						});
					});
				}
			},
		);
	}

	fn reload_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(path) = config::config_path() else {
			return;
		};
		let loaded = config::load(&path);
		self.config = Rc::new(loaded.config);
		self.config_error = loaded.error;
		if self.config_error.is_none() {
			self.show_notice("Config reloaded.", false, cx);
		}
		// Language servers, profile overrides and AI may have changed.
		self.configure_ai(cx);
		self.configure_previews(window, cx);
		self.reload_profiles(window, cx);
		cx.notify();
	}

	// ----- editing commands -----

	fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.reveal_editor(true, window, cx);
		let Some(buffer) = self.active_buffer().cloned() else {
			return;
		};
		let language = buffer.read(cx).language;
		let editor = buffer.read(cx).editor.clone();
		if !editor.read(cx).is_editable() {
			return;
		}
		let (text, first, last) = {
			let state = editor.read(cx);
			let rope = state.text();
			let range = state.selected_range();
			let first = rope.offset_to_point(range.start).row;
			let end = rope.offset_to_point(range.end);
			let last = if range.end > range.start && end.column == 0 && end.row > first {
				end.row - 1
			} else {
				end.row
			};
			(rope.to_string(), first, last)
		};
		let Some((span, replacement)) = comment::toggle(&text, first, last, &language) else {
			self.show_notice(
				format!("{} has no comment syntax.", language.name),
				false,
				cx,
			);
			return;
		};
		editor.update(cx, |state, cx| {
			state.set_selected_range(span.clone(), cx);
			state.replace(replacement.clone(), window, cx);
			state.set_selected_range(span.start..span.start + replacement.len(), cx);
		});
	}

	fn go_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.reveal_editor(false, window, cx);
		let Some(buffer) = self.active_buffer().cloned() else {
			return;
		};
		let editor = buffer.read(cx).editor.clone();
		let lines = editor.read(cx).text().lines_len();
		prompts::prompt_text(
			window,
			cx,
			format!("Go to line (1 to {lines}), optionally line:column"),
			"",
			None,
			move |input, window, cx| {
				let mut parts = input.trim().splitn(2, ':');
				let line: usize = parts
					.next()
					.and_then(|line| line.trim().parse().ok())
					.ok_or("Enter a line number.")?;
				let column: usize = parts
					.next()
					.and_then(|column| column.trim().parse().ok())
					.unwrap_or(1);
				let line = line.clamp(1, lines.max(1));
				editor.update(cx, |state, cx| {
					state.set_cursor_position(
						Position::new((line - 1) as u32, column.saturating_sub(1) as u32),
						window,
						cx,
					);
				});
				Ok(())
			},
		);
	}

	fn select_on_line(
		buffer: &Entity<Buffer>,
		line: u32,
		column: usize,
		len: usize,
		window: &mut Window,
		cx: &mut App,
	) {
		buffer.update(cx, |buffer, cx| {
			buffer.editor.update(cx, |state, cx| {
				let rope = state.text();
				let lines = rope.lines_len();
				let row = (line as usize).min(lines.saturating_sub(1));
				let start = rope.line_start_offset(row) + column;
				let end = (start + len).min(rope.line_end_offset(row));
				let start = start.min(end);
				let position = rope.offset_to_position(start);
				state.set_cursor_position(position, window, cx);
				state.set_selected_range(start..end, cx);
			});
		});
	}

	// ----- panels and pickers -----

	fn open_find_bar(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
		self.reveal_editor(true, window, cx);
		let Some(buffer) = self.active_buffer() else {
			return;
		};
		let editor = buffer.read(cx).editor.clone();
		self.find_visible = true;
		self.find_bar
			.update(cx, |bar, cx| bar.open(editor, replace, window, cx));
		cx.notify();
	}

	fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.find_visible = false;
		self.find_bar.update(cx, |bar, cx| bar.clear_highlights(cx));
		self.focus_editor(window, cx);
		cx.notify();
	}

	/// Focuses what the active tab shows: the editor or its preview.
	fn focus_editor(&self, window: &mut Window, cx: &mut App) {
		if self.focus_preview(window, cx) {
			return;
		}
		match self.active_buffer() {
			Some(buffer) => buffer
				.read(cx)
				.editor
				.read(cx)
				.focus_handle(cx)
				.focus(window, cx),
			None => self.focus.focus(window, cx),
		}
	}

	fn open_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let selected = self
			.active_buffer()
			.map(|buffer| buffer.read(cx).editor.read(cx).selected_value().to_string());
		self.search_visible = true;
		self.tools.output_visible = false;
		self.search
			.update(cx, |search, cx| search.focus(selected, window, cx));
		cx.notify();
	}

	fn on_search_event(
		&mut self,
		_: &Entity<ProjectSearch>,
		event: &ProjectSearchEvent,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		match event {
			ProjectSearchEvent::Close => {
				self.search_visible = false;
				self.focus_editor(window, cx);
				cx.notify();
			}
			ProjectSearchEvent::Open {
				location,
				line,
				column,
				len,
			} => {
				let (line, column, len) = (*line, *column, *len);
				self.open_location_then(
					location.clone(),
					window,
					cx,
					move |this, buffer, window, cx| {
						this.reveal_editor(false, window, cx);
						Self::select_on_line(&buffer, line, column, len, window, cx);
					},
				);
			}
		}
	}

	fn quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(root) = self.root(cx) else {
			self.show_notice("Open a folder to use quick open.", false, cx);
			return;
		};
		let cached = self
			.file_list
			.as_ref()
			.filter(|(cached_root, _)| *cached_root == root)
			.map(|(_, files)| files.clone());
		let view = cx.entity().downgrade();
		let on_pick = move |pick: Pick, window: &mut Window, cx: &mut App| {
			if let Pick::File(location) = pick {
				view.update(cx, |this, cx| this.open_location(location, window, cx))
					.ok();
			}
		};
		let picker = cx.new(|cx| Picker::files(root.clone(), cached.clone(), on_pick, window, cx));
		if cached.is_none()
			&& let Some(fs) = self.fs_for(root.host())
		{
			let picker = picker.downgrade();
			cx.spawn_in(window, async move |this, cx| {
				let result = runtime::spawn({
					let path = root.path().to_string();
					async move { fs.files(&path, 200_000).await }
				})
				.await;
				let files = Rc::new(result.unwrap_or_default());
				this.update(cx, |this, _| this.file_list = Some((root, files.clone())))
					.ok();
				picker
					.update_in(cx, |picker, window, cx| picker.set_files(files, window, cx))
					.ok();
			})
			.detach();
		}
		Self::open_picker(picker, window, cx);
	}

	fn command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let view = cx.entity().downgrade();
		let on_pick = move |pick: Pick, window: &mut Window, cx: &mut App| {
			if let Pick::Command(action) = pick {
				view.update(cx, |this, cx| this.focus_editor(window, cx))
					.ok();
				window.dispatch_action(action, cx);
			}
		};
		let mut entries = palette_entries();
		entries.extend(self.profile_palette_entries(cx));
		let picker = cx.new(|cx| Picker::commands(entries, on_pick, window, cx));
		Self::open_picker(picker, window, cx);
	}

	fn open_picker(picker: Entity<Picker>, window: &mut Window, cx: &mut App) {
		let first = std::cell::Cell::new(true);
		window.open_dialog(cx, move |dialog, window, cx| {
			if first.replace(false) {
				let state = picker.read(cx).state.clone();
				state.update(cx, |state, cx| state.focus(window, cx));
			}
			dialog
				.w(px(640.))
				.margin_top(px(72.))
				.p_0()
				.close_button(false)
				.child(picker.clone())
		});
	}

	fn on_tree_event(
		&mut self,
		_: &Entity<FileTree>,
		event: &TreeEvent,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		match event {
			TreeEvent::Open(location) => self.open_location(location.clone(), window, cx),
			TreeEvent::Renamed { from, to } => {
				self.file_list = None;
				for buffer in self.buffers.clone() {
					let location = buffer.read(cx).location.clone();
					let Some(location) = location else { continue };
					if location == *from {
						buffer.update(cx, |buffer, cx| buffer.set_location(to.clone(), cx));
					} else if location.starts_with(from)
						&& let Some(rest) = location.relative_to(from)
					{
						let mut path = to.path().to_string();
						for part in rest.split('/') {
							path = to.flavor().join(&path, part);
						}
						let moved = Location::new(to.host().clone(), path);
						buffer.update(cx, |buffer, cx| buffer.set_location(moved, cx));
					}
				}
				self.refresh_all_tools(window, cx);
				self.update_title(window, cx);
			}
			TreeEvent::Deleted(location) => {
				self.file_list = None;
				// Tabs without changes close with their file. Tabs with
				// unsaved changes stay open; saving them recreates the file.
				for index in (0..self.buffers.len()).rev() {
					let buffer = self.buffers[index].clone();
					let (inside, dirty) = {
						let buffer = buffer.read(cx);
						let inside = buffer
							.location
							.as_ref()
							.is_some_and(|open| open.starts_with(location));
						(inside, buffer.is_dirty())
					};
					if !inside {
						continue;
					}
					if dirty {
						buffer.update(cx, |buffer, _| buffer.disk = None);
					} else {
						self.close_buffer_now(index, window, cx);
					}
				}
			}
			TreeEvent::Error(message) => self.show_notice(message.clone(), true, cx),
		}
	}

	// ----- action handlers -----

	fn on_new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
		self.new_file(window, cx);
	}

	fn on_open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
		let receiver = cx.prompt_for_paths(PathPromptOptions {
			files: true,
			directories: false,
			multiple: true,
			prompt: Some("Open".into()),
		});
		cx.spawn_in(window, async move |this, cx| {
			let Some(paths) = receiver.await.ok().and_then(Result::ok).flatten() else {
				return;
			};
			this.update_in(cx, |this, window, cx| {
				for path in paths {
					this.open_path(path, window, cx);
				}
			})
			.ok();
		})
		.detach();
	}

	fn on_open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
		let receiver = cx.prompt_for_paths(PathPromptOptions {
			files: false,
			directories: true,
			multiple: false,
			prompt: Some("Open Folder".into()),
		});
		cx.spawn_in(window, async move |this, cx| {
			let Some(path) = receiver
				.await
				.ok()
				.and_then(Result::ok)
				.flatten()
				.and_then(|paths| paths.into_iter().next())
			else {
				return;
			};
			this.update_in(cx, |this, window, cx| {
				this.set_root(Some(Location::local(&path)), window, cx)
			})
			.ok();
		})
		.detach();
	}

	fn on_close_folder(&mut self, _: &CloseFolder, window: &mut Window, cx: &mut Context<Self>) {
		self.set_root(None, window, cx);
	}

	fn on_save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(buffer) = self.active_buffer().cloned() {
			self.save_buffer(buffer, false, window, cx, |_, _, _, _| {});
		}
	}

	fn on_save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(buffer) = self.active_buffer().cloned() {
			self.save_as(buffer, window, cx, |_, _, _, _| {});
		}
	}

	fn on_save_all(&mut self, _: &SaveAll, window: &mut Window, cx: &mut Context<Self>) {
		self.save_all(window, cx, |_, _, _, _| {});
	}

	fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(index) = self.active {
			self.close_tab(index, window, cx);
		}
	}

	fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(index) = self.active {
			let next = (index + 1) % self.buffers.len();
			self.activate(next, window, cx);
		}
	}

	fn on_previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(index) = self.active {
			let count = self.buffers.len();
			self.activate((index + count - 1) % count, window, cx);
		}
	}

	fn on_quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
		if self.can_close(window, cx) {
			window.remove_window();
		}
	}

	fn on_show_completions(
		&mut self,
		_: &ShowCompletions,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.reveal_editor(true, window, cx);
		if let Some(buffer) = self.active_buffer() {
			let editor = buffer.read(cx).editor.clone();
			editor.update(cx, |state, cx| state.show_completions(window, cx));
		}
	}

	/// F12, the menu and the palette: ask the active editor. The editor
	/// itself only goes to a definition on Ctrl+click.
	fn on_go_to_definition(
		&mut self,
		_: &GoToDefinition,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		if self.preview_mode(cx) == Mode::Full {
			return;
		}
		let Some(buffer) = self.active_buffer() else {
			return;
		};
		let focus = buffer.read(cx).editor.read(cx).focus_handle(cx);
		if !focus.contains_focused(window, cx) {
			focus.focus(window, cx);
		}
		window.dispatch_action(Box::new(gpui_kit::component::input::GoToDefinition), cx);
	}

	fn on_connect_to_host(
		&mut self,
		_: &ConnectToHost,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.connect_to_host(window, cx);
	}

	fn on_reconnect_host(&mut self, _: &ReconnectHost, _: &mut Window, cx: &mut Context<Self>) {
		self.reconnect(cx);
	}

	fn on_format_document(
		&mut self,
		_: &FormatDocument,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.format_document(window, cx);
	}

	fn on_trust_folder(&mut self, _: &TrustFolder, window: &mut Window, cx: &mut Context<Self>) {
		self.prompt_trust(None, window, cx);
	}

	fn on_toggle_output(&mut self, _: &ToggleOutput, _: &mut Window, cx: &mut Context<Self>) {
		self.tools.output_visible = !self.tools.output_visible;
		if self.tools.output_visible {
			self.search_visible = false;
		}
		cx.notify();
	}

	fn on_stop_command(&mut self, _: &StopCommand, _: &mut Window, cx: &mut Context<Self>) {
		self.stop_command(cx);
	}

	fn on_run_profile_command(
		&mut self,
		action: &RunProfileCommand,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.run_profile_command(&action.name, window, cx);
	}

	fn on_reveal(&mut self, _: &RevealActiveFile, _: &mut Window, cx: &mut Context<Self>) {
		let location = self
			.active_buffer()
			.and_then(|buffer| buffer.read(cx).location.clone());
		if let Some(location) = location {
			self.sidebar_visible = true;
			self.tree.update(cx, |tree, cx| tree.reveal(&location, cx));
			cx.notify();
		}
	}

	fn on_drop(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
		let paths: Vec<PathBuf> = paths.paths().to_vec();
		let mut opened_folder = false;
		for path in paths {
			if path.is_dir() {
				if !opened_folder {
					self.set_root(Some(Location::local(&path)), window, cx);
					opened_folder = true;
				}
			} else {
				self.open_path(path, window, cx);
			}
		}
	}

	// ----- rendering -----

	fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme().clone();
		let tabs = h_flex()
			.id("tabs")
			.flex_1()
			.min_w_0()
			.h_full()
			.overflow_x_scroll()
			.children(self.buffers.iter().enumerate().map(|(index, buffer)| {
				let buffer = buffer.read(cx);
				let active = Some(index) == self.active;
				let dirty = buffer.is_dirty();
				let tooltip: SharedString = buffer
					.location
					.as_ref()
					.map(|location| location.to_string())
					.unwrap_or_else(|| buffer.title())
					.into();
				h_flex()
					.id(ElementId::NamedInteger("tab".into(), buffer.id))
					.group("tab")
					.h_full()
					.pl_3()
					.pr_1()
					.gap_1()
					.flex_none()
					.text_sm()
					.cursor_pointer()
					.border_r_1()
					.border_color(theme.border)
					.when(active, |this| {
						this.bg(theme.tab_active)
							.text_color(theme.tab_active_foreground)
					})
					.when(!active, |this| {
						this.text_color(theme.tab_foreground)
							.hover(|this| this.bg(theme.list_hover))
					})
					.child(buffer.title())
					.child(
						div()
							.size(px(18.))
							.flex()
							.items_center()
							.justify_center()
							.rounded_sm()
							.when(dirty, |this| {
								this.child(
									div()
										.size(px(8.))
										.rounded_full()
										.bg(theme.foreground.opacity(0.7))
										.group_hover("tab", |this| this.invisible()),
								)
							})
							.child(
								div()
									.id(ElementId::NamedInteger("tab-close".into(), buffer.id))
									.absolute()
									.size(px(18.))
									.flex()
									.items_center()
									.justify_center()
									.rounded_sm()
									.invisible()
									.when(active && !dirty, |this| this.visible())
									.group_hover("tab", |this| this.visible())
									.hover(|this| this.bg(theme.secondary_hover))
									.child(Icon::new(IconName::Close).xsmall())
									.on_click(cx.listener(move |this, _, window, cx| {
										cx.stop_propagation();
										this.close_tab(index, window, cx);
									})),
							),
					)
					.tooltip(move |window, cx| {
						gpui_kit::component::tooltip::Tooltip::new(tooltip.clone())
							.build(window, cx)
					})
					.on_click(
						cx.listener(move |this, _, window, cx| this.activate(index, window, cx)),
					)
					.on_mouse_down(
						MouseButton::Middle,
						cx.listener(move |this, _, window, cx| this.close_tab(index, window, cx)),
					)
			}));
		h_flex()
			.h(px(34.))
			.flex_none()
			.bg(theme.tab_bar)
			.border_b_1()
			.border_color(theme.border)
			.child(tabs)
			.children(self.render_preview_buttons(cx))
	}

	/// Sends an editing action from the menu or the palette to the active
	/// editor. When the editor already has focus, the action came through it
	/// and it had nothing to do (Undo with an empty history propagates), so
	/// sending it again would loop forever.
	fn forward_to_editor(
		&mut self,
		action: Box<dyn gpui_kit::Action>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		if self.preview_mode(cx) == Mode::Full {
			self.reveal_editor_for(action, window, cx);
			return;
		}
		let Some(buffer) = self.active_buffer() else {
			return;
		};
		let focus = buffer.read(cx).editor.read(cx).focus_handle(cx);
		if focus.contains_focused(window, cx) {
			return;
		}
		focus.focus(window, cx);
		window.dispatch_action(action, cx);
	}

	fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme();
		let item = |text: SharedString| div().px_2().child(text);
		let mut right: Vec<gpui_kit::AnyElement> = Vec::new();
		if let Some(buffer) = self.active_buffer() {
			let buffer = buffer.read(cx);
			let state = buffer.editor.read(cx);
			let position = state.cursor_position();
			let selected = state.selected_range();
			let mut position_label =
				format!("Ln {}, Col {}", position.line + 1, position.character + 1);
			if !selected.is_empty() {
				position_label.push_str(&format!(" ({} selected)", selected.len()));
			}
			right.push(item(position_label.into()).into_any_element());
			right.push(item(buffer.indentation_label().into()).into_any_element());
			right.push(item(buffer.format.encoding.label().into()).into_any_element());
			let ending = if buffer.format.mixed_line_endings {
				format!("{} (mixed)", buffer.format.line_ending.label())
			} else {
				buffer.format.line_ending.label().to_string()
			};
			right.push(item(ending.into()).into_any_element());
			right.push(item(buffer.language.name.into()).into_any_element());
			if buffer.read_only.is_some() {
				right.push(
					item("Read-only".into())
						.text_color(theme.warning)
						.into_any_element(),
				);
			}
		}
		let (connection, connection_problem): (SharedString, bool) =
			if let Some(label) = &self.connecting {
				(format!("SSH: {label}: connecting").into(), false)
			} else {
				match self.root(cx).map(|root| root.host().clone()) {
					Some(Host::Ssh(label)) => match self.host_state(&label) {
						Some(ConnectionState::Connected) | None => {
							(format!("SSH: {label}").into(), false)
						}
						Some(state) => (format!("SSH: {label}: {}", state.label()).into(), true),
					},
					_ => ("Local".into(), false),
				}
			};
		h_flex()
			.h(px(24.))
			.flex_none()
			.px_1()
			.text_xs()
			.text_color(theme.muted_foreground)
			.bg(theme.status_bar)
			.border_t_1()
			.border_color(theme.status_bar_border)
			.child(item(connection).when(connection_problem, |this| this.text_color(theme.warning)))
			.child({
				let (label, untrusted): (SharedString, bool) = match self.active_profile(cx) {
					Some(profile) if profile.trusted() || profile.lines.is_empty() => {
						(profile.active.profile.name().to_string().into(), false)
					}
					Some(profile) => (
						format!("{} (not trusted)", profile.active.profile.name()).into(),
						true,
					),
					None => ("No profile".into(), false),
				};
				div()
					.id("profile-status")
					.px_2()
					.child(label)
					.when(untrusted, |this| {
						this.cursor_pointer().text_color(theme.warning).on_click(
							cx.listener(|this, _, window, cx| this.prompt_trust(None, window, cx)),
						)
					})
			})
			.children(self.server_summary(cx).map(item))
			.children(self.ai_summary(cx).map(|(label, failed)| {
				div()
					.px_2()
					.when(failed, |this| this.text_color(theme.warning))
					.child(label)
			}))
			.children(self.config_error.as_ref().map(|error| {
				let text: SharedString = match error.line {
					Some(line) => format!("Config error, line {line}: {}", error.message),
					None => format!("Config error: {}", error.message),
				}
				.into();
				div()
					.id("config-error")
					.px_2()
					.max_w(px(520.))
					.overflow_hidden()
					.whitespace_nowrap()
					.text_ellipsis()
					.text_color(theme.warning)
					.cursor_pointer()
					.child(text)
					.on_click(cx.listener(|this, _, window, cx| this.open_config(window, cx)))
			}))
			.child(
				div()
					.flex_1()
					.overflow_hidden()
					.whitespace_nowrap()
					.text_ellipsis()
					.px_2()
					.children(self.notice.as_ref().map(|(text, error)| {
						div()
							.text_color(if *error {
								theme.danger
							} else {
								theme.muted_foreground
							})
							.child(text.clone())
					})),
			)
			.children(right)
	}
}

fn dirs_home() -> Option<PathBuf> {
	std::env::var_os("USERPROFILE")
		.or_else(|| std::env::var_os("HOME"))
		.map(PathBuf::from)
}

impl Render for Workspace {
	fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme().clone();
		let editor_font = if self.config.editor.font_family.is_empty() {
			theme.mono_font_family.clone()
		} else {
			SharedString::from(self.config.editor.font_family.clone())
		};
		let font_size = px(self.config.editor.font_size);
		let active = self.active_buffer().cloned();
		let banner = active.as_ref().and_then(|buffer| {
			buffer
				.read(cx)
				.read_only
				.clone()
				.map(|reason| format!("Read-only: {reason}"))
		});
		let _ = window;
		v_flex()
			.id("workspace")
			.key_context(WORKSPACE)
			.track_focus(&self.focus)
			.size_full()
			.bg(theme.background)
			.text_color(theme.foreground)
			.on_action(cx.listener(Self::on_new_file))
			.on_action(cx.listener(Self::on_open_file))
			.on_action(cx.listener(Self::on_open_folder))
			.on_action(cx.listener(Self::on_close_folder))
			.on_action(cx.listener(Self::on_save))
			.on_action(cx.listener(Self::on_save_as))
			.on_action(cx.listener(Self::on_save_all))
			.on_action(cx.listener(Self::on_close_tab))
			.on_action(cx.listener(Self::on_next_tab))
			.on_action(cx.listener(Self::on_previous_tab))
			.on_action(cx.listener(Self::on_quit))
			.on_action(cx.listener(Self::on_show_completions))
			.on_action(cx.listener(Self::on_go_to_definition))
			.on_action(cx.listener(Self::on_reveal))
			.on_action(cx.listener(Self::on_connect_to_host))
			.on_action(cx.listener(Self::on_reconnect_host))
			.on_action(cx.listener(Self::on_format_document))
			.on_action(cx.listener(Self::on_trust_folder))
			.on_action(cx.listener(Self::on_toggle_output))
			.on_action(cx.listener(Self::on_stop_command))
			.on_action(cx.listener(Self::on_run_profile_command))
			.on_action(cx.listener(|this, _: &QuickOpen, window, cx| this.quick_open(window, cx)))
			.on_action(
				cx.listener(|this, _: &CommandPalette, window, cx| {
					this.command_palette(window, cx)
				}),
			)
			.on_action(
				cx.listener(|this, _: &FindInFile, window, cx| {
					this.open_find_bar(false, window, cx)
				}),
			)
			.on_action(
				cx.listener(|this, _: &Search, window, cx| this.open_find_bar(false, window, cx)),
			)
			.on_action(cx.listener(|this, _: &ReplaceInFile, window, cx| {
				this.open_find_bar(true, window, cx)
			}))
			.on_action(
				cx.listener(|this, _: &Replace, window, cx| this.open_find_bar(true, window, cx)),
			)
			.on_action(cx.listener(|this, _: &FindNext, window, cx| {
				if this.find_visible {
					this.find_bar.update(cx, |bar, cx| bar.next(window, cx));
				} else {
					this.open_find_bar(false, window, cx);
				}
			}))
			.on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
				if this.find_visible {
					this.find_bar.update(cx, |bar, cx| bar.previous(window, cx));
				}
			}))
			.on_action(cx.listener(|this, _: &FindInProject, window, cx| {
				this.open_project_search(window, cx)
			}))
			.on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
				this.sidebar_visible = !this.sidebar_visible;
				cx.notify();
			}))
			.on_action(
				cx.listener(|this, _: &ToggleComment, window, cx| this.toggle_comment(window, cx)),
			)
			.on_action(cx.listener(|this, _: &GoToLine, window, cx| this.go_to_line(window, cx)))
			.on_action(cx.listener(|this, _: &OpenConfig, window, cx| this.open_config(window, cx)))
			.on_action(cx.listener(|this, _: &TogglePreview, window, cx| {
				this.toggle_preview(Mode::Full, window, cx)
			}))
			.on_action(cx.listener(|this, _: &TogglePreviewToSide, window, cx| {
				this.toggle_preview(Mode::Side, window, cx)
			}))
			.on_action(
				cx.listener(|this, _: &GoToHeading, window, cx| this.pick_heading(window, cx)),
			)
			.on_action(cx.listener(|this, _: &RefreshTree, _, cx| {
				this.file_list = None;
				this.tree.update(cx, |tree, cx| tree.refresh(cx));
			}))
			.on_action(cx.listener(|this, _: &Undo, window, cx| {
				this.forward_to_editor(Box::new(Undo), window, cx)
			}))
			.on_action(cx.listener(|this, _: &Redo, window, cx| {
				this.forward_to_editor(Box::new(Redo), window, cx)
			}))
			.on_drop(cx.listener(Self::on_drop))
			.drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(theme.drop_target))
			.child(
				TitleBar::new()
					.child(div().flex().items_center().child(self.menu_bar.clone()))
					.child(div()),
			)
			.child(
				h_flex()
					.flex_1()
					.min_h_0()
					.when(self.sidebar_visible, |this| {
						this.child(
							div()
								.w(px(SIDEBAR_WIDTH))
								.h_full()
								.flex_none()
								.border_r_1()
								.border_color(cx.theme().sidebar_border)
								.child(self.tree.clone()),
						)
					})
					.child(
						v_flex()
							.flex_1()
							.min_w_0()
							.h_full()
							.when(!self.buffers.is_empty(), |this| {
								this.child(self.render_tabs(cx))
							})
							.when(self.find_visible && active.is_some(), |this| {
								this.child(self.find_bar.clone())
							})
							.children(banner.map(|text| {
								div()
									.px_3()
									.py_1()
									.text_xs()
									.bg(cx.theme().warning.opacity(0.12))
									.text_color(cx.theme().warning)
									.child(text)
							}))
							.child(div().flex_1().min_h_0().when_some(active, |div, buffer| {
								let editor = buffer.read(cx).editor.clone();
								// The element sets the read-only state on every frame.
								let read_only = buffer.read(cx).read_only.is_some();
								let editor = Editor::new(&editor)
									.readonly(read_only)
									.bordered(false)
									.size_full()
									.font_family(editor_font.clone())
									.text_size(font_size);
								div.child(self.render_content(&buffer, editor, cx))
							}))
							.when(self.search_visible, |this| {
								this.child(
									div()
										.h(px(SEARCH_PANEL_HEIGHT))
										.flex_none()
										.border_t_1()
										.border_color(cx.theme().border)
										.child(self.search.clone()),
								)
							})
							.when(self.tools.output_visible, |this| {
								this.child(
									div()
										.h(px(SEARCH_PANEL_HEIGHT))
										.flex_none()
										.border_t_1()
										.border_color(cx.theme().border)
										.child(self.tools.output.clone()),
								)
							}),
					),
			)
			.child(self.render_status_bar(cx))
	}
}
