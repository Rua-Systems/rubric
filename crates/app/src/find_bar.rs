//! Find and replace in the active file, with case, whole word and regular
//! expression options.
use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
	EditorState, Input, InputEvent, InputState, RangeDecoration, RangeDecorationCollection,
	RangeDecorationStyle, RopeExt as _,
};
use gpui_kit::component::{
	ActiveTheme as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
	AppContext as _, Context, Entity, EntityId, EventEmitter, Focusable, InteractiveElement as _,
	IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
	prelude::FluentBuilder as _, px,
};
use regex::Regex;
use rubric_core::search::SearchQuery;

/// More matches than this are not highlighted or counted.
const MAX_MATCHES: usize = 20_000;

pub enum FindBarEvent {
	Close,
}

pub struct FindBar {
	pub find: Entity<InputState>,
	pub replace: Entity<InputState>,
	pub show_replace: bool,
	case_sensitive: bool,
	whole_word: bool,
	regex: bool,
	target: Option<Entity<EditorState>>,
	decorations: Option<(EntityId, RangeDecorationCollection)>,
	matches: Vec<Range<usize>>,
	current: Option<usize>,
	error: Option<String>,
	target_subscription: Option<Subscription>,
	_subscriptions: Vec<Subscription>,
}

impl EventEmitter<FindBarEvent> for FindBar {}

impl FindBar {
	pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
		let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
		let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
		let subscriptions = vec![
			cx.subscribe_in(
				&find,
				window,
				|this, _, event: &InputEvent, window, cx| match event {
					InputEvent::Change => {
						this.current = None;
						this.recompute(cx);
						this.select_nearest(window, cx);
					}
					InputEvent::PressEnter { shift, .. } => {
						if *shift {
							this.previous(window, cx);
						} else {
							this.next(window, cx);
						}
					}
					_ => {}
				},
			),
			cx.subscribe_in(
				&replace,
				window,
				|this, _, event: &InputEvent, window, cx| {
					if let InputEvent::PressEnter { secondary, .. } = event {
						if *secondary {
							this.replace_all(window, cx);
						} else {
							this.replace_current(window, cx);
						}
					}
				},
			),
		];
		Self {
			find,
			replace,
			show_replace: false,
			case_sensitive: false,
			whole_word: false,
			regex: false,
			target: None,
			decorations: None,
			matches: Vec::new(),
			current: None,
			error: None,
			target_subscription: None,
			_subscriptions: subscriptions,
		}
	}

	/// Shows the bar for `editor`, seeded with its selection when that is a
	/// single line.
	pub fn open(
		&mut self,
		editor: Entity<EditorState>,
		replace: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.show_replace = replace;
		let selected = editor.read(cx).selected_value().to_string();
		self.set_target(Some(editor), cx);
		if !selected.is_empty() && !selected.contains('\n') && selected.len() < 200 {
			self.find
				.update(cx, |state, cx| state.set_value(selected, window, cx));
		}
		let len = self.find.read(cx).value().len();
		self.find.update(cx, |state, cx| {
			state.set_selected_range(0..len, cx);
		});
		self.find.focus_handle(cx).focus(window, cx);
		self.current = None;
		self.recompute(cx);
		cx.notify();
	}

	/// Points the bar at another editor (the active tab changed).
	pub fn set_target(&mut self, editor: Option<Entity<EditorState>>, cx: &mut Context<Self>) {
		let same = match (&self.target, &editor) {
			(Some(a), Some(b)) => a.entity_id() == b.entity_id(),
			(None, None) => true,
			_ => false,
		};
		if same {
			return;
		}
		self.clear_highlights(cx);
		self.target = editor;
		self.target_subscription = self.target.as_ref().map(|editor| {
			cx.subscribe(editor, |this, _, event: &InputEvent, cx| {
				if matches!(event, InputEvent::Change) {
					this.recompute(cx);
				}
			})
		});
		self.current = None;
		self.recompute(cx);
	}

	/// Hides the highlights (the bar was closed).
	pub fn clear_highlights(&mut self, cx: &mut Context<Self>) {
		if let Some((_, collection)) = self.decorations.take() {
			collection.dispose(cx);
		}
		self.matches.clear();
		self.current = None;
	}

	fn query(&self, cx: &Context<Self>) -> SearchQuery {
		SearchQuery {
			pattern: self.find.read(cx).value().to_string(),
			regex: self.regex,
			case_sensitive: self.case_sensitive,
			whole_word: self.whole_word,
			max_results: MAX_MATCHES,
		}
	}

	fn compiled(&self, cx: &Context<Self>) -> Option<Result<Regex, String>> {
		let query = self.query(cx);
		if query.pattern.is_empty() {
			return None;
		}
		Some(query.to_regex().map_err(|err| err.to_string()))
	}

	/// Recomputes the matches and their highlights.
	pub fn recompute(&mut self, cx: &mut Context<Self>) {
		self.matches.clear();
		self.error = None;
		let Some(editor) = self.target.clone() else {
			cx.notify();
			return;
		};
		match self.compiled(cx) {
			None => {}
			Some(Err(error)) => self.error = Some(error),
			Some(Ok(regex)) => {
				let text = editor.read(cx).text().to_string();
				for found in regex.find_iter(&text) {
					if found.start() == found.end() {
						continue;
					}
					self.matches.push(found.range());
					if self.matches.len() >= MAX_MATCHES {
						break;
					}
				}
			}
		}
		if let Some(current) = self.current
			&& current >= self.matches.len()
		{
			self.current = None;
		}
		self.paint(cx);
		cx.notify();
	}

	fn paint(&mut self, cx: &mut Context<Self>) {
		let Some(editor) = self.target.clone() else {
			return;
		};
		let theme = cx.theme();
		let normal = theme.warning.opacity(0.22);
		let active = theme.warning.opacity(0.5);
		let decorations: Vec<RangeDecoration> = self
			.matches
			.iter()
			.enumerate()
			.map(|(index, range)| {
				RangeDecoration::new(range.clone())
					.with_style(RangeDecorationStyle::Fill)
					.with_color(if Some(index) == self.current {
						active
					} else {
						normal
					})
			})
			.collect();
		let editor_id = editor.entity_id();
		match &self.decorations {
			Some((id, collection)) if *id == editor_id => collection.set(decorations, cx),
			_ => {
				if let Some((_, old)) = self.decorations.take() {
					old.dispose(cx);
				}
				let collection = editor.update(cx, |state, cx| {
					state.create_range_decorations_collection(decorations, cx)
				});
				self.decorations = Some((editor_id, collection));
			}
		}
	}

	fn select_match(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
		let Some(editor) = self.target.clone() else {
			return;
		};
		let Some(range) = self.matches.get(index).cloned() else {
			return;
		};
		self.current = Some(index);
		let refocus = self.find.focus_handle(cx).contains_focused(window, cx)
			|| self.replace.focus_handle(cx).contains_focused(window, cx);
		let focused = window.focused(cx);
		editor.update(cx, |state, cx| {
			let position = state.text().offset_to_position(range.start);
			state.set_cursor_position(position, window, cx);
			state.set_selected_range(range.clone(), cx);
		});
		if refocus && let Some(focused) = focused {
			focused.focus(window, cx);
		}
		self.paint(cx);
		cx.notify();
	}

	/// Selects the first match at or after the cursor, without moving past
	/// the current one (used while typing the query).
	fn select_nearest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(editor) = &self.target else {
			return;
		};
		let from = editor.read(cx).selected_range().start;
		if let Some(index) = self
			.matches
			.iter()
			.position(|range| range.start >= from)
			.or(if self.matches.is_empty() {
				None
			} else {
				Some(0)
			}) {
			self.select_match(index, window, cx);
		}
	}

	pub fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		if self.matches.is_empty() {
			return;
		}
		let index = match self.current {
			Some(current) => (current + 1) % self.matches.len(),
			None => {
				let from = self
					.target
					.as_ref()
					.map(|editor| editor.read(cx).selected_range().end)
					.unwrap_or(0);
				self.matches
					.iter()
					.position(|range| range.start >= from)
					.unwrap_or(0)
			}
		};
		self.select_match(index, window, cx);
	}

	pub fn previous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		if self.matches.is_empty() {
			return;
		}
		let count = self.matches.len();
		let index = match self.current {
			Some(current) => (current + count - 1) % count,
			None => {
				let from = self
					.target
					.as_ref()
					.map(|editor| editor.read(cx).selected_range().start)
					.unwrap_or(0);
				self.matches
					.iter()
					.rposition(|range| range.end <= from)
					.unwrap_or(count - 1)
			}
		};
		self.select_match(index, window, cx);
	}

	/// The replacement for one match, with `$1` style groups expanded when
	/// the query is a regular expression.
	fn replacement_for(&self, regex: &Regex, matched: &str, cx: &Context<Self>) -> String {
		let replacement = self.replace.read(cx).value().to_string();
		if self.regex {
			regex.replace(matched, replacement.as_str()).into_owned()
		} else {
			replacement
		}
	}

	pub fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(editor) = self.target.clone() else {
			return;
		};
		if !editor.read(cx).is_editable() {
			return;
		}
		let Some(Ok(regex)) = self.compiled(cx) else {
			return;
		};
		let Some(index) = self.current else {
			self.next(window, cx);
			return;
		};
		let Some(range) = self.matches.get(index).cloned() else {
			return;
		};
		let matched = editor.read(cx).text().slice(range.clone()).to_string();
		let replacement = self.replacement_for(&regex, &matched, cx);
		let focused = window.focused(cx);
		editor.update(cx, |state, cx| {
			state.set_selected_range(range.clone(), cx);
			state.replace(replacement.clone(), window, cx);
		});
		if let Some(focused) = focused {
			focused.focus(window, cx);
		}
		// The editor's change event recomputed the matches.
		let after = range.start + replacement.len();
		self.current = None;
		if let Some(next) = self.matches.iter().position(|range| range.start >= after) {
			self.select_match(next, window, cx);
		} else if !self.matches.is_empty() {
			self.select_match(0, window, cx);
		}
	}

	pub fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(editor) = self.target.clone() else {
			return;
		};
		if !editor.read(cx).is_editable() || self.matches.is_empty() {
			return;
		}
		let Some(Ok(regex)) = self.compiled(cx) else {
			return;
		};
		let replacement = self.replace.read(cx).value().to_string();
		let text = editor.read(cx).text().to_string();
		let new_text = if self.regex {
			regex.replace_all(&text, replacement.as_str()).into_owned()
		} else {
			regex
				.replace_all(&text, regex::NoExpand(&replacement))
				.into_owned()
		};
		if new_text == text {
			return;
		}
		let focused = window.focused(cx);
		editor.update(cx, |state, cx| {
			let position = state.cursor_position();
			state.replace_all(new_text, window, cx);
			state.set_cursor_position(position, window, cx);
		});
		if let Some(focused) = focused {
			focused.focus(window, cx);
		}
	}

	/// The number of matches in the target editor.
	pub fn match_count(&self) -> usize {
		self.matches.len()
	}

	/// Sets the search options: case sensitive, whole word, regex.
	pub fn set_options(
		&mut self,
		case_sensitive: bool,
		whole_word: bool,
		regex: bool,
		cx: &mut Context<Self>,
	) {
		self.case_sensitive = case_sensitive;
		self.whole_word = whole_word;
		self.regex = regex;
		self.recompute(cx);
	}

	fn toggle(&mut self, option: u8, cx: &mut Context<Self>) {
		match option {
			0 => self.case_sensitive = !self.case_sensitive,
			1 => self.whole_word = !self.whole_word,
			_ => self.regex = !self.regex,
		}
		self.current = None;
		self.recompute(cx);
	}

	fn status(&self) -> SharedString {
		if let Some(error) = &self.error {
			return error.clone().into();
		}
		match (self.matches.len(), self.current) {
			(0, _) => "No results".into(),
			(count, Some(current)) => format!("{} of {count}", current + 1).into(),
			(count, None) if count >= MAX_MATCHES => format!("{count}+ results").into(),
			(count, None) => format!("{count} results").into(),
		}
	}
}

impl Render for FindBar {
	fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let theme = cx.theme().clone();
		let has_query = !self.find.read(cx).value().is_empty();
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
		v_flex()
			.id("find-bar")
			.key_context("FindBar")
			.w_full()
			.px_2()
			.py_1()
			.gap_1()
			.border_b_1()
			.border_color(theme.border)
			.bg(theme.tab_bar)
			.capture_key_down(cx.listener(|_, event: &gpui_kit::KeyDownEvent, _, cx| {
				if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
					cx.stop_propagation();
					cx.emit(FindBarEvent::Close);
				}
			}))
			.child(
				h_flex()
					.gap_1()
					.child(div().w(px(320.)).child(Input::new(&self.find).small()))
					.child(toggle("find-case", "Aa", self.case_sensitive, 0, cx))
					.child(toggle("find-word", "W", self.whole_word, 1, cx))
					.child(toggle("find-regex", ".*", self.regex, 2, cx))
					.child(
						div()
							.min_w(px(90.))
							.px_2()
							.text_xs()
							.text_color(if self.error.is_some() {
								theme.danger
							} else {
								theme.muted_foreground
							})
							.when(has_query || self.error.is_some(), |this| {
								this.child(self.status())
							}),
					)
					.child(
						Button::new("find-previous")
							.xsmall()
							.ghost()
							.icon(IconName::ArrowUp)
							.tooltip("Previous (Shift+Enter)")
							.on_click(cx.listener(|this, _, window, cx| this.previous(window, cx))),
					)
					.child(
						Button::new("find-next")
							.xsmall()
							.ghost()
							.icon(IconName::ArrowDown)
							.tooltip("Next (Enter)")
							.on_click(cx.listener(|this, _, window, cx| this.next(window, cx))),
					)
					.child(
						Button::new("find-toggle-replace")
							.xsmall()
							.ghost()
							.icon(IconName::Replace)
							.selected(self.show_replace)
							.tooltip("Replace")
							.on_click(cx.listener(|this, _, _, cx| {
								this.show_replace = !this.show_replace;
								cx.notify();
							})),
					)
					.child(div().flex_1())
					.child(
						Button::new("find-close")
							.xsmall()
							.ghost()
							.icon(IconName::Close)
							.on_click(cx.listener(|_, _, _, cx| cx.emit(FindBarEvent::Close))),
					),
			)
			.when(self.show_replace, |this| {
				this.child(
					h_flex()
						.gap_1()
						.child(div().w(px(320.)).child(Input::new(&self.replace).small()))
						.child(
							Button::new("replace-one")
								.xsmall()
								.outline()
								.label("Replace")
								.on_click(cx.listener(|this, _, window, cx| {
									this.replace_current(window, cx)
								})),
						)
						.child(
							Button::new("replace-all")
								.xsmall()
								.outline()
								.label("Replace All")
								.on_click(
									cx.listener(|this, _, window, cx| this.replace_all(window, cx)),
								),
						),
				)
			})
	}
}
