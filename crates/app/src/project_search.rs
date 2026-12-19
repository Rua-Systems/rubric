//! Find in project: searches every file under the open folder, respecting
//! `.gitignore`, on the machine that holds the files.
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
	ActiveTheme as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
	AppContext as _, Context, ElementId, Entity, EventEmitter, Focusable, InteractiveElement as _,
	IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
	Styled as _, Subscription, Task, UniformListScrollHandle, Window, div,
	prelude::FluentBuilder as _, px, uniform_list,
};
use rubric_core::fs::FileSystem;
use rubric_core::location::Location;
use rubric_core::runtime;
use rubric_core::search::{SearchMatch, SearchQuery};

const MAX_RESULTS: usize = 5000;

pub enum ProjectSearchEvent {
	/// Open a file and select a range on a line (zero-based line, byte
	/// column and length).
	Open {
		location: Location,
		line: u32,
		column: usize,
		len: usize,
	},
	Close,
}

#[derive(Clone)]
enum ResultRow {
	File { path: SharedString, count: usize },
	Match(usize),
}

pub struct ProjectSearch {
	pub input: Entity<InputState>,
	case_sensitive: bool,
	whole_word: bool,
	regex: bool,
	root: Option<Location>,
	fs: Option<Arc<dyn FileSystem>>,
	results: Vec<SearchMatch>,
	rows: Vec<ResultRow>,
	status: SharedString,
	error: bool,
	task: Option<Task<()>>,
	scroll: UniformListScrollHandle,
	_subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProjectSearchEvent> for ProjectSearch {}

impl ProjectSearch {
	pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
		let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in project"));
		let subscriptions =
			vec![
				cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
					if let InputEvent::PressEnter { .. } = event {
						this.run(cx);
					}
				}),
			];
		Self {
			input,
			case_sensitive: false,
			whole_word: false,
			regex: false,
			root: None,
			fs: None,
			results: Vec::new(),
			rows: Vec::new(),
			status: "".into(),
			error: false,
			task: None,
			scroll: UniformListScrollHandle::new(),
			_subscriptions: subscriptions,
		}
	}

	pub fn set_root(&mut self, root: Option<Location>, fs: Option<Arc<dyn FileSystem>>) {
		self.root = root;
		self.fs = fs;
		self.results.clear();
		self.rows.clear();
		self.status = "".into();
		self.task = None;
	}

	pub fn focus(&mut self, query: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
		if let Some(query) = query.filter(|query| !query.is_empty() && !query.contains('\n')) {
			self.input
				.update(cx, |state, cx| state.set_value(query, window, cx));
		}
		let len = self.input.read(cx).value().len();
		self.input
			.update(cx, |state, cx| state.set_selected_range(0..len, cx));
		self.input.focus_handle(cx).focus(window, cx);
	}

	/// The number of matches found by the last search.
	pub fn result_count(&self) -> usize {
		self.results.len()
	}

	fn run(&mut self, cx: &mut Context<Self>) {
		let pattern = self.input.read(cx).value().to_string();
		if pattern.is_empty() {
			return;
		}
		let (Some(root), Some(fs)) = (self.root.clone(), self.fs.clone()) else {
			self.status = "Open a folder to search in it.".into();
			self.error = true;
			cx.notify();
			return;
		};
		let query = SearchQuery {
			pattern,
			regex: self.regex,
			case_sensitive: self.case_sensitive,
			whole_word: self.whole_word,
			max_results: MAX_RESULTS,
		};
		if let Err(err) = query.to_regex() {
			self.status = err.to_string().into();
			self.error = true;
			cx.notify();
			return;
		}
		self.status = "Searching...".into();
		self.error = false;
		self.results.clear();
		self.rows.clear();
		cx.notify();
		let started = std::time::Instant::now();
		self.task = Some(cx.spawn(async move |this, cx| {
			let result = runtime::spawn({
				let path = root.path().to_string();
				async move { fs.search(&path, query).await }
			})
			.await;
			this.update(cx, |this, cx| {
				match result {
					Ok(results) => this.show(results, started.elapsed()),
					Err(err) => {
						this.status = format!("Search failed: {err:#}").into();
						this.error = true;
					}
				}
				this.task = None;
				cx.notify();
			})
			.ok();
		}));
	}

	fn show(&mut self, results: Vec<SearchMatch>, elapsed: std::time::Duration) {
		let mut rows = Vec::new();
		let mut files = 0;
		let mut index = 0;
		while index < results.len() {
			let path = results[index].path.clone();
			let count = results[index..]
				.iter()
				.take_while(|result| result.path == path)
				.count();
			rows.push(ResultRow::File {
				path: path.into(),
				count,
			});
			rows.extend((index..index + count).map(ResultRow::Match));
			index += count;
			files += 1;
		}
		let more = if results.len() >= MAX_RESULTS {
			" (stopped at the limit)"
		} else {
			""
		};
		self.status = match results.len() {
			0 => format!("No results ({} ms)", elapsed.as_millis()),
			count => format!(
				"{count} results in {files} files{more} ({} ms)",
				elapsed.as_millis()
			),
		}
		.into();
		self.results = results;
		self.rows = rows;
	}

	fn open(&self, index: usize, cx: &mut Context<Self>) {
		let (Some(root), Some(result)) = (&self.root, self.results.get(index)) else {
			return;
		};
		let flavor = root.flavor();
		let mut path = root.path().to_string();
		for part in result.path.split('/') {
			path = flavor.join(&path, part);
		}
		cx.emit(ProjectSearchEvent::Open {
			location: Location::new(root.host().clone(), path),
			line: result.line,
			column: result.column,
			len: result.end - result.start,
		});
	}

	fn toggle(&mut self, option: u8, cx: &mut Context<Self>) {
		match option {
			0 => self.case_sensitive = !self.case_sensitive,
			1 => self.whole_word = !self.whole_word,
			_ => self.regex = !self.regex,
		}
		cx.notify();
	}

	fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
		let theme = cx.theme();
		match self.rows[index].clone() {
			ResultRow::File { path, count } => h_flex()
				.id(ElementId::NamedInteger("search-file".into(), index as u64))
				.h(px(22.))
				.px_2()
				.gap_2()
				.text_sm()
				.child(div().text_color(theme.foreground).child(path))
				.child(
					div()
						.text_xs()
						.text_color(theme.muted_foreground)
						.child(count.to_string()),
				)
				.into_any_element(),
			ResultRow::Match(result_index) => {
				let result = &self.results[result_index];
				let text = &result.line_text;
				let before = text[..result.start].trim_start().to_string();
				let matched = text[result.start..result.end].to_string();
				let after = text[result.end..].to_string();
				h_flex()
					.id(ElementId::NamedInteger("search-match".into(), index as u64))
					.h(px(22.))
					.pl(px(24.))
					.pr_2()
					.gap_2()
					.text_sm()
					.cursor_pointer()
					.hover(|this| this.bg(theme.list_hover))
					.child(
						div()
							.w(px(48.))
							.flex_none()
							.text_xs()
							.text_color(theme.muted_foreground)
							.child((result.line + 1).to_string()),
					)
					.child(
						h_flex()
							.flex_1()
							.overflow_hidden()
							.whitespace_nowrap()
							.font_family(theme.mono_font_family.clone())
							.text_color(theme.muted_foreground)
							.child(before)
							.child(
								div()
									.bg(theme.warning.opacity(0.3))
									.text_color(theme.foreground)
									.child(matched),
							)
							.child(after),
					)
					.on_click(cx.listener(move |this, _, _, cx| this.open(result_index, cx)))
					.into_any_element()
			}
		}
	}
}

impl Render for ProjectSearch {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme().clone();
		let toggle = |id: &'static str,
		              label: &'static str,
		              on: bool,
		              option: u8,
		              cx: &mut Context<Self>| {
			Button::new(id)
				.xsmall()
				.ghost()
				.label(label)
				.selected(on)
				.on_click(cx.listener(move |this, _, _, cx| this.toggle(option, cx)))
		};
		let view = cx.entity();
		v_flex()
			.id("project-search")
			.key_context("ProjectSearch")
			.size_full()
			.bg(theme.background)
			.capture_key_down(cx.listener(|_, event: &gpui_kit::KeyDownEvent, _, cx| {
				if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
					cx.stop_propagation();
					cx.emit(ProjectSearchEvent::Close);
				}
			}))
			.child(
				h_flex()
					.px_2()
					.py_1()
					.gap_1()
					.border_b_1()
					.border_color(theme.border)
					.child(div().w(px(360.)).child(Input::new(&self.input).small()))
					.child(toggle("search-case", "Aa", self.case_sensitive, 0, cx))
					.child(toggle("search-word", "W", self.whole_word, 1, cx))
					.child(toggle("search-regex", ".*", self.regex, 2, cx))
					.child(
						Button::new("search-run")
							.xsmall()
							.ghost()
							.icon(IconName::Search)
							.tooltip("Search (Enter)")
							.on_click(cx.listener(|this, _, _, cx| this.run(cx))),
					)
					.child(
						div()
							.flex_1()
							.px_2()
							.text_xs()
							.overflow_hidden()
							.whitespace_nowrap()
							.text_color(if self.error {
								theme.danger
							} else {
								theme.muted_foreground
							})
							.child(self.status.clone()),
					)
					.child(
						Button::new("search-close")
							.xsmall()
							.ghost()
							.icon(IconName::Close)
							.on_click(
								cx.listener(|_, _, _, cx| cx.emit(ProjectSearchEvent::Close)),
							),
					),
			)
			.child(
				div()
					.flex_1()
					.min_h_0()
					.when(!self.rows.is_empty(), |this| {
						this.child(
							uniform_list("search-results", self.rows.len(), move |range, _, cx| {
								view.update(cx, |this, cx| {
									range
										.map(|index| this.render_row(index, cx))
										.collect::<Vec<_>>()
								})
							})
							.track_scroll(&self.scroll)
							.size_full(),
						)
					}),
			)
	}
}
