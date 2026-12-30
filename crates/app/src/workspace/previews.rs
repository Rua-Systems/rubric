//! Showing Markdown buffers as a preview.
use std::collections::HashMap;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, RopeExt as _};
use gpui_kit::component::{
	ActiveTheme as _, IconName, ResizableState, Selectable as _, Sizable as _, h_flex, h_resizable,
	resizable_panel,
};
use gpui_kit::{
	Action, AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement,
	ParentElement as _, Styled as _, Subscription, Window, canvas, div,
};
use rubric_core::config::PreviewOpen;
use rubric_core::markdown;

use super::Workspace;
use crate::buffer::Buffer;
use crate::picker::{Pick, Picker};
use crate::preview::{Mode, Place, Preview, PreviewEvent};

struct Entry {
	mode: Mode,
	view: Entity<Preview>,
	_subscription: Subscription,
}

/// The previews that are on, by buffer id.
pub(super) struct Previews {
	entries: HashMap<u64, Entry>,
	split: Entity<ResizableState>,
	/// An action for the editor, once a frame shows it again.
	pending: Option<Box<dyn Action>>,
}

impl Previews {
	pub(super) fn new(cx: &mut App) -> Self {
		Self {
			entries: HashMap::new(),
			split: cx.new(|_| ResizableState::default()),
			pending: None,
		}
	}

	pub(super) fn close(&mut self, id: u64) {
		self.entries.remove(&id);
	}
}

fn is_markdown(buffer: &Buffer) -> bool {
	buffer.language.id == "markdown"
}

impl Workspace {
	/// How the active buffer is shown.
	pub fn preview_mode(&self, cx: &App) -> Mode {
		self.active_buffer()
			.and_then(|buffer| self.previews.entries.get(&buffer.read(cx).id))
			.map_or(Mode::Editor, |entry| entry.mode)
	}

	/// The preview of the active buffer, when it is on.
	pub fn preview(&self, cx: &App) -> Option<&Entity<Preview>> {
		let id = self.active_buffer()?.read(cx).id;
		self.previews.entries.get(&id).map(|entry| &entry.view)
	}

	/// Switches a preview mode on, or back to the editor alone.
	pub(super) fn toggle_preview(
		&mut self,
		mode: Mode,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let Some(buffer) = self.active_buffer().cloned() else {
			return;
		};
		// A new, unnamed text may well become Markdown.
		if !is_markdown(buffer.read(cx)) && buffer.read(cx).location.is_some() {
			self.show_notice("Only Markdown files have a preview.", false, cx);
			return;
		}
		let next = if self.preview_mode(cx) == mode {
			Mode::Editor
		} else {
			mode
		};
		self.set_preview_mode(&buffer, next, true, window, cx);
	}

	/// `preview_leads`: the editor goes where the preview is, when the editor
	/// was hidden.
	fn set_preview_mode(
		&mut self,
		buffer: &Entity<Buffer>,
		mode: Mode,
		preview_leads: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let id = buffer.read(cx).id;
		let previous = self
			.previews
			.entries
			.get(&id)
			.map_or(Mode::Editor, |entry| entry.mode);
		if mode == previous {
			return;
		}
		if previous == Mode::Full
			&& preview_leads
			&& let Some(entry) = self.previews.entries.get(&id)
		{
			entry.view.update(cx, |view, cx| view.move_editor(cx));
		}
		if mode == Mode::Editor {
			self.previews.close(id);
		} else {
			let place = self.place_of(buffer, cx);
			let config = self.config.preview.clone();
			let entry = self.previews.entries.entry(id).or_insert_with(|| {
				let view = cx.new(|cx| {
					let mut view = Preview::new(buffer.clone(), place, config, window, cx);
					view.start_at_editor(cx);
					view
				});
				let subscription = cx.subscribe_in(&view, window, Self::on_preview_event);
				Entry {
					mode,
					view,
					_subscription: subscription,
				}
			});
			entry.mode = mode;
			let leads = preview_leads && previous == Mode::Full;
			entry.view.update(cx, |view, cx| {
				view.set_beside_editor(mode == Mode::Side, leads, cx)
			});
		}
		if self.active_buffer() == Some(buffer) {
			self.focus_editor(window, cx);
		}
		cx.notify();
	}

	/// Applies the configured way to open Markdown files.
	pub(super) fn preview_on_open(
		&mut self,
		buffer: &Entity<Buffer>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		let mode = match self.config.preview.open {
			PreviewOpen::Editor => return,
			PreviewOpen::Side => Mode::Side,
			PreviewOpen::Preview => Mode::Full,
		};
		let content = buffer.read(cx);
		if is_markdown(content) && content.editor.read(cx).text().len() > 0 {
			self.set_preview_mode(buffer, mode, false, window, cx);
		}
	}

	/// Shows the editor of the active buffer when only its preview is shown:
	/// something is about to use it.
	pub(super) fn reveal_editor(
		&mut self,
		preview_leads: bool,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		if self.preview_mode(cx) == Mode::Full
			&& let Some(buffer) = self.active_buffer().cloned()
		{
			self.set_preview_mode(&buffer, Mode::Side, preview_leads, window, cx);
		}
	}

	/// Shows the editor and gives it an action. Actions follow the last drawn
	/// frame, so this one waits for a frame with the editor in it.
	pub(super) fn reveal_editor_for(
		&mut self,
		action: Box<dyn Action>,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		self.reveal_editor(true, window, cx);
		self.previews.pending = Some(action);
	}

	fn place_of(&self, buffer: &Entity<Buffer>, cx: &App) -> Place {
		let document = buffer.read(cx).location.clone();
		Place {
			fs: document
				.as_ref()
				.and_then(|document| self.fs_for(document.host())),
			root: self.root(cx),
			document,
		}
	}

	/// Tells the previews about a new config.
	pub(super) fn configure_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		for entry in self.previews.entries.values() {
			let config = self.config.preview.clone();
			entry
				.view
				.update(cx, |view, cx| view.set_config(config, window, cx));
		}
	}

	/// Images may have been edited in another program.
	pub(super) fn check_preview_images(&mut self, cx: &mut Context<Self>) {
		for entry in self.previews.entries.values() {
			entry.view.update(cx, |view, cx| view.check_images(cx));
		}
	}

	fn on_preview_event(
		&mut self,
		_: &Entity<Preview>,
		event: &PreviewEvent,
		window: &mut Window,
		cx: &mut Context<Self>,
	) {
		match event {
			PreviewEvent::Notice(text) => self.show_notice(text.clone(), false, cx),
			PreviewEvent::Open {
				location,
				line,
				anchor,
			} => {
				let mode = self.preview_mode(cx);
				let (line, anchor) = (*line, anchor.clone());
				self.open_location_then(
					location.clone(),
					window,
					cx,
					move |this, buffer, window, cx| {
						// Following links between documents keeps reading.
						if is_markdown(buffer.read(cx)) && this.preview_mode(cx) == Mode::Editor {
							this.set_preview_mode(&buffer, mode, false, window, cx);
						}
						if let Some(line) = line {
							this.reveal_editor(false, window, cx);
							Self::select_on_line(&buffer, line as u32 - 1, 0, 0, window, cx);
						} else if let Some(anchor) = anchor
							&& let Some(preview) = this.preview(cx).cloned()
						{
							preview.update(cx, |view, cx| view.go_to_anchor(&anchor, cx));
						}
					},
				);
			}
		}
	}

	/// The headings of the active Markdown file, to jump to one.
	pub(super) fn pick_heading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let Some(buffer) = self.active_buffer().cloned() else {
			return;
		};
		if !is_markdown(buffer.read(cx)) {
			self.show_notice("Only Markdown files have headings.", false, cx);
			return;
		}
		let headings = markdown::headings(&buffer.read(cx).text(cx));
		if headings.is_empty() {
			self.show_notice("This file has no headings.", false, cx);
			return;
		}
		let view = cx.entity().downgrade();
		let on_pick = move |pick: Pick, window: &mut Window, cx: &mut App| {
			let Pick::Heading(offset) = pick else {
				return;
			};
			view.update(cx, |this, cx| {
				if this.preview_mode(cx) == Mode::Full {
					if let Some(preview) = this.preview(cx).cloned() {
						preview.update(cx, |view, cx| view.go_to_offset(offset, cx));
					}
					this.focus_editor(window, cx);
				} else {
					let row = {
						let text = buffer.read(cx).editor.read(cx).text();
						text.offset_to_point(offset.min(text.len())).row
					};
					Self::select_on_line(&buffer, row as u32, 0, 0, window, cx);
				}
			})
			.ok();
		};
		let picker = cx.new(|cx| Picker::headings(headings, on_pick, window, cx));
		Self::open_picker(picker, window, cx);
	}

	// ----- rendering -----

	/// The buttons at the end of the tab bar.
	pub(super) fn render_preview_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
		let buffer = self.active_buffer()?.read(cx);
		let mode = self.preview_mode(cx);
		if !is_markdown(buffer) && mode == Mode::Editor {
			return None;
		}
		let button = |id, icon, tooltip, target, cx: &mut Context<Self>| {
			Button::new(id)
				.icon(icon)
				.tooltip(tooltip)
				.small()
				.ghost()
				.selected(mode == target)
				.on_click(
					cx.listener(move |this, _, window, cx| this.toggle_preview(target, window, cx)),
				)
		};
		Some(
			h_flex()
				.flex_none()
				.h_full()
				.px_1()
				.gap_1()
				.border_l_1()
				.border_color(cx.theme().border)
				.child(button(
					"preview-side",
					IconName::PanelRight,
					"Preview to the Side (Ctrl+K V)",
					Mode::Side,
					cx,
				))
				.child(button(
					"preview-full",
					IconName::BookOpen,
					"Preview (Ctrl+Shift+V)",
					Mode::Full,
					cx,
				))
				.into_any_element(),
		)
	}

	/// The editor, its preview, or both.
	pub(super) fn render_content(
		&mut self,
		buffer: &Entity<Buffer>,
		editor: Editor,
		cx: &mut Context<Self>,
	) -> AnyElement {
		let mode = self.preview_mode(cx);
		let Some(preview) = self.preview(cx).cloned() else {
			return editor.into_any_element();
		};
		let place = self.place_of(buffer, cx);
		preview.update(cx, |view, cx| view.set_place(place, cx));
		let pending = self.previews.pending.take().map(|action| {
			canvas(
				|_, _, _| {},
				move |_, _, window, cx| {
					window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
				},
			)
			.absolute()
			.size_0()
		});
		match mode {
			Mode::Editor => editor.into_any_element(),
			Mode::Full => div().size_full().child(preview).into_any_element(),
			Mode::Side => div()
				.size_full()
				.child(
					h_resizable("preview-split")
						.with_state(&self.previews.split)
						.child(resizable_panel().child(editor))
						.child(resizable_panel().child(preview)),
				)
				.children(pending)
				.into_any_element(),
		}
	}

	/// Focuses the preview when it hides the editor.
	pub(super) fn focus_preview(&self, window: &mut Window, cx: &mut App) -> bool {
		if self.preview_mode(cx) != Mode::Full {
			return false;
		}
		let Some(preview) = self.preview(cx) else {
			return false;
		};
		preview.focus_handle(cx).focus(window, cx);
		true
	}
}
