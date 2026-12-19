//! The sidebar file tree. Folders load when they are first expanded.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::AnyElement;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
	App, Context, ElementId, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
	IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
	StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, WeakEntity, Window, div,
	prelude::FluentBuilder as _, px, uniform_list,
};
use rubric_core::fs::{DirEntry, FileSystem};
use rubric_core::location::Location;
use rubric_core::runtime;

use crate::actions::OpenFolder;
use crate::prompts::{self, Choice};

/// Version control folders, left out of the tree as in most editors. Quick
/// open and find in project skip them too.
const HIDDEN_FOLDERS: [&str; 3] = [".git", ".hg", ".svn"];

fn shown(entry: &DirEntry) -> bool {
	!(entry.is_dir && HIDDEN_FOLDERS.contains(&entry.name.as_str()))
}

pub enum TreeEvent {
	Open(Location),
	Renamed { from: Location, to: Location },
	Deleted(Location),
	Error(String),
}

#[derive(Clone)]
struct Row {
	path: String,
	name: SharedString,
	depth: usize,
	is_dir: bool,
	expanded: bool,
	is_symlink: bool,
}

pub struct FileTree {
	focus: FocusHandle,
	fs: Option<Arc<dyn FileSystem>>,
	root: Option<Location>,
	children: HashMap<String, Vec<DirEntry>>,
	expanded: HashSet<String>,
	loading: HashSet<String>,
	rows: Vec<Row>,
	selected: Option<String>,
	/// A path to select and scroll to once its folder has loaded.
	pending_reveal: Option<String>,
	scroll: UniformListScrollHandle,
}

impl EventEmitter<TreeEvent> for FileTree {}

impl Focusable for FileTree {
	fn focus_handle(&self, _: &App) -> FocusHandle {
		self.focus.clone()
	}
}

impl FileTree {
	pub fn new(cx: &mut Context<Self>) -> Self {
		Self {
			focus: cx.focus_handle(),
			fs: None,
			root: None,
			children: HashMap::new(),
			expanded: HashSet::new(),
			loading: HashSet::new(),
			rows: Vec::new(),
			selected: None,
			pending_reveal: None,
			scroll: UniformListScrollHandle::new(),
		}
	}

	pub fn root(&self) -> Option<&Location> {
		self.root.as_ref()
	}

	pub fn set_root(
		&mut self,
		root: Option<Location>,
		fs: Option<Arc<dyn FileSystem>>,
		cx: &mut Context<Self>,
	) {
		self.children.clear();
		self.expanded.clear();
		self.loading.clear();
		self.rows.clear();
		self.selected = None;
		self.root = root;
		self.fs = fs;
		if let Some(root) = self.root.clone() {
			self.expanded.insert(root.path().to_string());
			self.load(root.path().to_string(), cx);
		}
		cx.notify();
	}

	fn location(&self, path: &str) -> Option<Location> {
		self.root
			.as_ref()
			.map(|root| Location::new(root.host().clone(), path.to_string()))
	}

	fn load(&mut self, dir: String, cx: &mut Context<Self>) {
		let Some(fs) = self.fs.clone() else {
			return;
		};
		if !self.loading.insert(dir.clone()) {
			return;
		}
		cx.spawn(async move |this, cx| {
			let result = runtime::spawn({
				let dir = dir.clone();
				async move { fs.list(&dir).await }
			})
			.await;
			this.update(cx, |this, cx| {
				this.loading.remove(&dir);
				match result {
					Ok(entries) => {
						this.children.insert(dir, entries);
					}
					Err(err) => {
						this.expanded.remove(&dir);
						cx.emit(TreeEvent::Error(format!("Cannot list {dir}: {err:#}")));
					}
				}
				this.rebuild();
				this.finish_reveal(cx);
				cx.notify();
			})
			.ok();
		})
		.detach();
	}

	fn rebuild(&mut self) {
		let mut rows = Vec::new();
		if let Some(root) = &self.root {
			self.push_rows(root.path(), 0, &mut rows);
		}
		self.rows = rows;
	}

	/// Appends the rows of `dir` and its expanded subfolders in display order.
	fn push_rows(&self, dir: &str, depth: usize, rows: &mut Vec<Row>) {
		let Some(entries) = self.children.get(dir) else {
			return;
		};
		for entry in entries.iter().filter(|entry| shown(entry)) {
			let expanded = entry.is_dir && self.expanded.contains(&entry.path);
			rows.push(Row {
				path: entry.path.clone(),
				name: entry.name.clone().into(),
				depth,
				is_dir: entry.is_dir,
				expanded,
				is_symlink: entry.is_symlink,
			});
			if expanded {
				self.push_rows(&entry.path, depth + 1, rows);
			}
		}
	}

	fn toggle(&mut self, path: &str, cx: &mut Context<Self>) {
		if self.expanded.remove(path) {
			self.rebuild();
		} else {
			self.expanded.insert(path.to_string());
			if self.children.contains_key(path) {
				self.rebuild();
			} else {
				self.load(path.to_string(), cx);
			}
		}
		cx.notify();
	}

	/// Reloads every loaded folder.
	pub fn refresh(&mut self, cx: &mut Context<Self>) {
		let dirs: Vec<String> = self.children.keys().cloned().collect();
		for dir in dirs {
			if self.expanded.contains(&dir) {
				self.load(dir, cx);
			} else {
				self.children.remove(&dir);
			}
		}
	}

	fn refresh_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
		if self.children.contains_key(dir) || self.expanded.contains(dir) {
			self.load(dir.to_string(), cx);
		}
	}

	/// Expands the folders above `location` and selects it.
	pub fn reveal(&mut self, location: &Location, cx: &mut Context<Self>) {
		let Some(root) = self.root.clone() else {
			return;
		};
		if !location.starts_with(&root) {
			return;
		}
		let flavor = root.flavor();
		let mut dir = flavor.parent(location.path());
		while let Some(current) = dir {
			if !flavor.starts_with(&current, root.path()) {
				break;
			}
			if self.expanded.insert(current.clone()) && !self.children.contains_key(&current) {
				self.load(current.clone(), cx);
			}
			if current == root.path() {
				break;
			}
			dir = flavor.parent(&current);
		}
		self.pending_reveal = Some(location.path().to_string());
		self.rebuild();
		self.finish_reveal(cx);
		cx.notify();
	}

	fn finish_reveal(&mut self, _cx: &mut Context<Self>) {
		let Some(path) = self.pending_reveal.clone() else {
			return;
		};
		if let Some(index) = self.rows.iter().position(|row| row.path == path) {
			self.selected = Some(path);
			self.pending_reveal = None;
			self.scroll.scroll_to_item(index, ScrollStrategy::Center);
		}
	}

	pub fn select(&mut self, location: Option<&Location>, cx: &mut Context<Self>) {
		self.selected = location.map(|location| location.path().to_string());
		cx.notify();
	}

	fn on_row_click(&mut self, row: &Row, cx: &mut Context<Self>) {
		self.selected = Some(row.path.clone());
		if row.is_dir {
			self.toggle(&row.path, cx);
		} else if let Some(location) = self.location(&row.path) {
			cx.emit(TreeEvent::Open(location));
		}
		cx.notify();
	}

	fn parent_of(&self, path: &str) -> Option<String> {
		self.root
			.as_ref()
			.and_then(|root| root.flavor().parent(path))
	}

	fn new_entry(
		&mut self,
		dir: String,
		folder: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(fs) = self.fs.clone() else {
			return;
		};
		let Some(root) = self.root.clone() else {
			return;
		};
		let this = cx.entity().downgrade();
		let title = if folder { "New Folder" } else { "New File" };
		prompts::prompt_text(window, cx, title, "", None, move |name, _, cx| {
			let name = name.trim().to_string();
			validate_name(&name)?;
			let path = root.flavor().join(&dir, &name);
			let fs = fs.clone();
			let dir = dir.clone();
			let host = root.host().clone();
			let this = this.clone();
			cx.spawn(async move |cx| {
				let result = runtime::spawn({
					let path = path.clone();
					async move {
						if folder {
							fs.create_dir(&path).await
						} else {
							fs.create_file(&path).await
						}
					}
				})
				.await;
				this.update(cx, |this, cx| {
					match result {
						Ok(()) => {
							this.expanded.insert(dir.clone());
							this.refresh_dir(&dir, cx);
							let location = Location::new(host, path);
							this.pending_reveal = Some(location.path().to_string());
							if !folder {
								cx.emit(TreeEvent::Open(location));
							}
						}
						Err(err) => cx.emit(TreeEvent::Error(format!("{err:#}"))),
					}
					cx.notify();
				})
				.ok();
			})
			.detach();
			Ok(())
		});
	}

	fn rename(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
		let (Some(fs), Some(root)) = (self.fs.clone(), self.root.clone()) else {
			return;
		};
		let flavor = root.flavor();
		let Some(parent) = flavor.parent(&path) else {
			return;
		};
		let name = flavor.file_name(&path).unwrap_or_default().to_string();
		let stem = name
			.rfind('.')
			.filter(|index| *index > 0)
			.unwrap_or(name.len());
		let this = cx.entity().downgrade();
		let initial = name.clone();
		prompts::prompt_text(
			window,
			cx,
			"Rename",
			&initial,
			Some(0..stem),
			move |new_name, _, cx| {
				let new_name = new_name.trim().to_string();
				validate_name(&new_name)?;
				if new_name == name {
					return Ok(());
				}
				let to = flavor.join(&parent, &new_name);
				let from = path.clone();
				let (fs, parent, host, this) = (
					fs.clone(),
					parent.clone(),
					root.host().clone(),
					this.clone(),
				);
				cx.spawn(async move |cx| {
					let result = runtime::spawn({
						let (from, to) = (from.clone(), to.clone());
						async move { fs.rename(&from, &to).await }
					})
					.await;
					this.update(cx, |this, cx| {
						match result {
							Ok(()) => {
								this.refresh_dir(&parent, cx);
								this.selected = Some(to.clone());
								cx.emit(TreeEvent::Renamed {
									from: Location::new(host.clone(), from),
									to: Location::new(host, to),
								});
							}
							Err(err) => cx.emit(TreeEvent::Error(format!("{err:#}"))),
						}
						cx.notify();
					})
					.ok();
				})
				.detach();
				Ok(())
			},
		);
	}

	fn delete(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
		let (Some(fs), Some(root)) = (self.fs.clone(), self.root.clone()) else {
			return;
		};
		let name = root
			.flavor()
			.file_name(&path)
			.unwrap_or_default()
			.to_string();
		let (message, button) = if fs.deletes_to_trash() {
			(format!("Move \"{name}\" to the trash?"), "Move to Trash")
		} else {
			(
				format!(
					"Delete \"{name}\" from {}? This cannot be undone.",
					root.host()
				),
				"Delete",
			)
		};
		let parent = self.parent_of(&path);
		let this = cx.entity().downgrade();
		prompts::confirm(
			window,
			cx,
			"Delete",
			message,
			vec![("Cancel", Choice::Normal), (button, Choice::Danger)],
			move |choice, _, cx| {
				if choice != 1 {
					return;
				}
				let (fs, path, parent, host, this) = (
					fs.clone(),
					path.clone(),
					parent.clone(),
					root.host().clone(),
					this.clone(),
				);
				cx.spawn(async move |cx| {
					let result = runtime::spawn({
						let path = path.clone();
						async move { fs.delete(&path).await }
					})
					.await;
					this.update(cx, |this, cx| {
						match result {
							Ok(()) => {
								this.expanded.remove(&path);
								this.children.remove(&path);
								if let Some(parent) = parent {
									this.refresh_dir(&parent, cx);
								}
								cx.emit(TreeEvent::Deleted(Location::new(host, path)));
							}
							Err(err) => cx.emit(TreeEvent::Error(format!("{err:#}"))),
						}
						cx.notify();
					})
					.ok();
				})
				.detach();
			},
		);
	}

	fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
		let theme = cx.theme();
		let selected = self.selected.as_deref() == Some(row.path.as_str());
		let icon = if row.is_dir {
			if row.expanded {
				IconName::FolderOpen
			} else {
				IconName::Folder
			}
		} else {
			IconName::File
		};
		let chevron = if row.is_dir {
			Some(if row.expanded {
				IconName::ChevronDown
			} else {
				IconName::ChevronRight
			})
		} else {
			None
		};
		let click_row = row.clone();
		let menu_row = row.clone();
		let view: WeakEntity<Self> = cx.entity().downgrade();
		div()
			.id(ElementId::NamedInteger("tree-row".into(), index as u64))
			.w_full()
			.h(px(24.))
			.flex()
			.items_center()
			.gap_1()
			.pl(px(8. + 14. * row.depth as f32))
			.pr_2()
			.text_sm()
			.cursor_pointer()
			.when(selected, |this| this.bg(theme.list_active))
			.when(!selected, |this| {
				this.hover(|this| this.bg(theme.list_hover))
			})
			.child(div().w(px(14.)).flex_none().children(
				chevron.map(|icon| Icon::new(icon).xsmall().text_color(theme.muted_foreground)),
			))
			.child(Icon::new(icon).small().text_color(if row.is_dir {
				theme.muted_foreground
			} else {
				theme.foreground.opacity(0.7)
			}))
			.child(
				div()
					.flex_1()
					.overflow_hidden()
					.text_ellipsis()
					.whitespace_nowrap()
					.text_color(if row.is_symlink {
						theme.link
					} else {
						theme.sidebar_foreground
					})
					.child(row.name.clone()),
			)
			.on_click(cx.listener(move |this, _, _, cx| this.on_row_click(&click_row, cx)))
			.context_menu(move |menu, _, _| {
				let row = menu_row.clone();
				let dir = if row.is_dir {
					row.path.clone()
				} else {
					view.upgrade()
						.and_then(|_| parent_path(&row.path))
						.unwrap_or_default()
				};
				menu.item(menu_item(&view, "New File", {
					let dir = dir.clone();
					move |this, window, cx| this.new_entry(dir.clone(), false, window, cx)
				}))
				.item(menu_item(&view, "New Folder", {
					let dir = dir.clone();
					move |this, window, cx| this.new_entry(dir.clone(), true, window, cx)
				}))
				.separator()
				.item(menu_item(&view, "Rename...", {
					let path = row.path.clone();
					move |this, window, cx| this.rename(path.clone(), window, cx)
				}))
				.item(menu_item(&view, "Delete", {
					let path = row.path.clone();
					move |this, window, cx| this.delete(path.clone(), window, cx)
				}))
			})
			.into_any_element()
	}
}

/// The parent of a path in either flavor (the tree only needs a guess for
/// its menus; real operations use the root's flavor).
fn parent_path(path: &str) -> Option<String> {
	let cut = path.rfind(['/', '\\'])?;
	Some(if cut == 0 {
		path[..1].to_string()
	} else {
		path[..cut].to_string()
	})
}

fn menu_item(
	view: &WeakEntity<FileTree>,
	label: &'static str,
	run: impl Fn(&mut FileTree, &mut Window, &mut Context<FileTree>) + 'static,
) -> PopupMenuItem {
	let view = view.clone();
	let run = std::rc::Rc::new(run);
	PopupMenuItem::new(label).on_click(move |_, window, cx| {
		// Run once the menu has closed, from the tree: a dialog opened here
		// gives the focus back to the tree when it closes, not to the menu
		// that no longer exists, which would leave the keyboard dead.
		let view = view.clone();
		let run = run.clone();
		window.defer(cx, move |window, cx| {
			view.update(cx, |this, cx| {
				this.focus.focus(window, cx);
				run(this, window, cx);
			})
			.ok();
		});
	})
}

/// Rejects names that are empty or contain a path separator.
fn validate_name(name: &str) -> Result<(), String> {
	if name.is_empty() {
		return Err("Enter a name.".into());
	}
	if name.contains(['/', '\\']) || name == "." || name == ".." {
		return Err("A name cannot contain / or \\.".into());
	}
	Ok(())
}

impl Render for FileTree {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme();
		let header = h_flex()
			.h(px(30.))
			.px_3()
			.justify_between()
			.text_xs()
			.text_color(theme.muted_foreground)
			.child(
				self.root
					.as_ref()
					.map(|root| {
						let name = root
							.file_name()
							.map(str::to_string)
							.unwrap_or_else(|| root.path().to_string());
						match root.host() {
							rubric_core::location::Host::Local => name.to_uppercase(),
							host => format!("{} ({host})", name.to_uppercase()),
						}
					})
					.unwrap_or_else(|| "NO FOLDER".to_string()),
			);
		let Some(root) = self.root.clone() else {
			return v_flex()
				.size_full()
				.bg(theme.sidebar)
				.child(header)
				.child(
					v_flex().p_3().gap_2().child(
						Button::new("open-folder")
							.small()
							.outline()
							.label("Open Folder")
							.on_click(|_, window, cx| {
								window.dispatch_action(Box::new(OpenFolder), cx)
							}),
					),
				)
				.into_any_element();
		};
		let rows = self.rows.clone();
		let view = cx.entity();
		let root_path = root.path().to_string();
		let weak = view.downgrade();
		v_flex()
			.id("file-tree")
			.track_focus(&self.focus)
			.size_full()
			.bg(theme.sidebar)
			.child(header)
			.child(
				div()
					.id("file-tree-body")
					.flex_1()
					.min_h_0()
					.child(
						uniform_list("file-tree-rows", rows.len(), {
							let view = view.clone();
							move |range, _, cx| {
								view.update(cx, |this, cx| {
									range
										.filter_map(|index| {
											let row = this.rows.get(index)?.clone();
											Some(this.render_row(index, &row, cx))
										})
										.collect::<Vec<_>>()
								})
							}
						})
						.track_scroll(&self.scroll)
						.size_full(),
					)
					.context_menu(move |menu, _, _| {
						menu.item(menu_item(&weak, "New File", {
							let dir = root_path.clone();
							move |this, window, cx| this.new_entry(dir.clone(), false, window, cx)
						}))
						.item(menu_item(&weak, "New Folder", {
							let dir = root_path.clone();
							move |this, window, cx| this.new_entry(dir.clone(), true, window, cx)
						}))
						.separator()
						.item(menu_item(
							&weak,
							"Refresh",
							|this, _, cx| this.refresh(cx),
						))
					}),
			)
			.into_any_element()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn entry(name: &str, is_dir: bool) -> DirEntry {
		DirEntry {
			name: name.into(),
			path: format!("/p/{name}"),
			is_dir,
			is_symlink: false,
		}
	}

	#[test]
	fn version_control_folders_are_hidden() {
		assert!(!shown(&entry(".git", true)));
		assert!(!shown(&entry(".svn", true)));
		assert!(shown(&entry(".gitignore", false)));
		assert!(shown(&entry(".github", true)));
		// A file that happens to be named .git (a worktree link) stays visible.
		assert!(shown(&entry(".git", false)));
	}
}
