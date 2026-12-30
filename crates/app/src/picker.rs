//! Quick open (`Ctrl+P`) and the command palette (`Ctrl+Shift+P`).
use std::rc::Rc;

use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::{
	Action, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
	SharedString, Styled as _, Window, div, px,
};
use rubric_core::fuzzy;
use rubric_core::location::Location;
use rubric_core::markdown::Heading;

use crate::actions::PaletteEntry;

/// How many files quick open shows at once.
const MAX_SHOWN: usize = 100;

type OnPick = Rc<dyn Fn(Pick, &mut Window, &mut App)>;

pub enum Pick {
	File(Location),
	Command(Box<dyn Action>),
	/// An SSH alias or a typed `user@host:port`.
	Host(String),
	/// The byte offset of a heading.
	Heading(usize),
}

enum Kind {
	Files {
		root: Location,
		/// Paths relative to the root, with `/`.
		files: Rc<Vec<String>>,
		loading: bool,
	},
	Commands(Vec<PaletteEntry>),
	/// Aliases from `~/.ssh/config`; the typed text is offered too.
	Hosts(Vec<String>),
	/// The headings of a Markdown file.
	Headings(Vec<Heading>),
}

pub struct Picker {
	pub state: Entity<CommandState>,
	kind: Kind,
	query: String,
	/// Indices of the shown items in `files` (quick open only).
	shown: Vec<usize>,
	on_pick: OnPick,
}

impl Picker {
	pub fn files(
		root: Location,
		files: Option<Rc<Vec<String>>>,
		on_pick: impl Fn(Pick, &mut Window, &mut App) + 'static,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		let loading = files.is_none();
		let mut this = Self {
			state: cx.new(|cx| CommandState::new(window, cx)),
			kind: Kind::Files {
				root,
				files: files.unwrap_or_default(),
				loading,
			},
			query: String::new(),
			shown: Vec::new(),
			on_pick: Rc::new(on_pick),
		};
		this.filter();
		if loading {
			this.state
				.update(cx, |state, cx| state.set_loading(true, window, cx));
		}
		this
	}

	pub fn commands(
		entries: Vec<PaletteEntry>,
		on_pick: impl Fn(Pick, &mut Window, &mut App) + 'static,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		Self {
			state: cx.new(|cx| CommandState::new(window, cx)),
			kind: Kind::Commands(entries),
			query: String::new(),
			shown: Vec::new(),
			on_pick: Rc::new(on_pick),
		}
	}

	pub fn hosts(
		aliases: Vec<String>,
		on_pick: impl Fn(Pick, &mut Window, &mut App) + 'static,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		let mut this = Self {
			state: cx.new(|cx| CommandState::new(window, cx)),
			kind: Kind::Hosts(aliases),
			query: String::new(),
			shown: Vec::new(),
			on_pick: Rc::new(on_pick),
		};
		this.filter();
		this
	}

	pub fn headings(
		headings: Vec<Heading>,
		on_pick: impl Fn(Pick, &mut Window, &mut App) + 'static,
		window: &mut Window,
		cx: &mut Context<Self>,
	) -> Self {
		Self {
			state: cx.new(|cx| CommandState::new(window, cx)),
			kind: Kind::Headings(headings),
			query: String::new(),
			shown: Vec::new(),
			on_pick: Rc::new(on_pick),
		}
	}

	/// The typed host, when it is not one of the shown aliases.
	fn typed_host(&self) -> Option<String> {
		let Kind::Hosts(aliases) = &self.kind else {
			return None;
		};
		let typed = self.query.trim();
		let exact = self.shown.iter().any(|index| aliases[*index] == typed);
		(!typed.is_empty() && !exact).then(|| typed.to_string())
	}

	/// Supplies the file list once it has loaded.
	pub fn set_files(
		&mut self,
		list: Rc<Vec<String>>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		if let Kind::Files { files, loading, .. } = &mut self.kind {
			*files = list;
			*loading = false;
		}
		self.filter();
		self.state
			.update(cx, |state, cx| state.set_loading(false, window, cx));
		cx.notify();
	}

	fn filter(&mut self) {
		match &self.kind {
			Kind::Files { files, .. } => {
				self.shown = fuzzy::rank(&self.query, files.iter().map(String::as_str), MAX_SHOWN);
			}
			Kind::Hosts(aliases) => {
				self.shown =
					fuzzy::rank(&self.query, aliases.iter().map(String::as_str), MAX_SHOWN);
			}
			Kind::Commands(_) | Kind::Headings(_) => {}
		}
	}

	fn confirm(&mut self, row: usize, window: &mut Window, cx: &mut App) {
		let pick = match &self.kind {
			Kind::Files { root, files, .. } => {
				let Some(relative) = self.shown.get(row).and_then(|index| files.get(*index)) else {
					return;
				};
				let flavor = root.flavor();
				let mut path = root.path().to_string();
				for part in relative.split('/') {
					path = flavor.join(&path, part);
				}
				Pick::File(Location::new(root.host().clone(), path))
			}
			Kind::Commands(entries) => {
				let Some(entry) = entries.get(row) else {
					return;
				};
				Pick::Command(entry.action.boxed_clone())
			}
			Kind::Headings(headings) => {
				let Some(heading) = headings.get(row) else {
					return;
				};
				Pick::Heading(heading.offset)
			}
			Kind::Hosts(aliases) => match self.shown.get(row) {
				Some(index) => Pick::Host(aliases[*index].clone()),
				None => match self.typed_host() {
					Some(typed) => Pick::Host(typed),
					None => return,
				},
			},
		};
		let on_pick = self.on_pick.clone();
		gpui_kit::component::WindowExt::close_dialog(window, cx);
		window.defer(cx, move |window, cx| on_pick(pick, window, cx));
	}
}

fn file_row(relative: &str) -> CommandItem {
	let (dir, name) = match relative.rfind('/') {
		Some(cut) => (relative[..cut].to_string(), relative[cut + 1..].to_string()),
		None => (String::new(), relative.to_string()),
	};
	let name: SharedString = name.into();
	let dir: SharedString = dir.into();
	CommandItem::new()
		.label(relative.to_string())
		.child(move |_, cx| {
			h_flex()
				.w_full()
				.gap_2()
				.overflow_hidden()
				.child(div().flex_none().child(name.clone()))
				.child(
					div()
						.flex_1()
						.overflow_hidden()
						.whitespace_nowrap()
						.text_ellipsis()
						.text_xs()
						.text_color(cx.theme().muted_foreground)
						.child(dir.clone()),
				)
		})
}

fn command_row(entry: &PaletteEntry) -> CommandItem {
	let label: SharedString = entry.label.clone();
	let keys: SharedString = entry.keys.into();
	CommandItem::new()
		.label(entry.label.clone())
		.child(move |_, cx| {
			h_flex()
				.w_full()
				.justify_between()
				.gap_4()
				.child(label.clone())
				.child(
					div()
						.text_xs()
						.text_color(cx.theme().muted_foreground)
						.child(keys.clone()),
				)
		})
}

fn heading_row(heading: &Heading) -> CommandItem {
	let text: SharedString = heading.text.clone().into();
	let indent = px(f32::from(heading.level - 1) * 14.);
	CommandItem::new()
		.label(text.clone())
		.child(move |_, _| div().pl(indent).child(text.clone()))
}

impl Render for Picker {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let view = cx.entity().downgrade();
		let on_confirm = {
			let view = view.clone();
			move |index: gpui_kit::component::IndexPath, window: &mut Window, cx: &mut App| {
				view.update(cx, |this, cx| this.confirm(index.row, window, cx))
					.ok();
			}
		};
		let command = Command::new(&self.state)
			.large()
			.bordered(false)
			.on_confirm(on_confirm);
		match &self.kind {
			Kind::Files { files, loading, .. } => {
				let items: Vec<CommandItem> = self
					.shown
					.iter()
					.filter_map(|index| files.get(*index))
					.map(|relative| file_row(relative))
					.collect();
				let empty: SharedString = if *loading {
					"Listing files...".into()
				} else {
					"No matching files".into()
				};
				command
					.filterable(false)
					.placeholder("Go to file")
					.items(items)
					.empty(move |_, _, cx| {
						div()
							.p_3()
							.text_sm()
							.text_color(cx.theme().muted_foreground)
							.child(empty.clone())
					})
					.on_query(move |query, _, cx| {
						let query = query.to_string();
						view.update(cx, |this, cx| {
							this.query = query;
							this.filter();
							cx.notify();
						})
						.ok();
					})
					.into_any_element()
			}
			Kind::Commands(entries) => command
				.placeholder("Run a command")
				.items(entries.iter().map(command_row).collect::<Vec<_>>())
				.into_any_element(),
			Kind::Headings(headings) => command
				.placeholder("Go to heading")
				.items(headings.iter().map(heading_row).collect::<Vec<_>>())
				.into_any_element(),
			Kind::Hosts(aliases) => {
				let mut items: Vec<CommandItem> = self
					.shown
					.iter()
					.map(|index| CommandItem::new().label(aliases[*index].clone()))
					.collect();
				if let Some(typed) = self.typed_host() {
					items.push(CommandItem::new().label(format!("Connect to {typed}")));
				}
				command
					.filterable(false)
					.placeholder("SSH host alias or user@host:port")
					.items(items)
					.empty(|_, _, cx| {
						div()
							.p_3()
							.text_sm()
							.text_color(cx.theme().muted_foreground)
							.child("No hosts in ~/.ssh/config. Type user@host:port.")
					})
					.on_query(move |query, _, cx| {
						let query = query.to_string();
						view.update(cx, |this, cx| {
							this.query = query;
							this.filter();
							cx.notify();
						})
						.ok();
					})
					.into_any_element()
			}
		}
	}
}
